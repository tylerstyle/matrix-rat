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
const AVATAR_TIMEOUT: Duration = Duration::from_secs(20);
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
/// (`matrix_sdk::media::LOCAL_MXC_SERVER_NAME`, private in `matrix-sdk` 0.20.0).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BudgetError {
    TimedOut,
    Closed,
}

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
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, BudgetError> {
    let Some(budget) = budget else {
        return Ok(None);
    };
    match rt::timeout(BUDGET_WAIT, budget.acquire(bytes)).await {
        Ok(Ok(permit)) => Ok(Some(permit)),
        Ok(Err(_)) => Err(BudgetError::Closed),
        Err(_) => Err(BudgetError::TimedOut),
    }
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
        let id = (key, full);
        if !lock_or_recover(&self.busy).insert(id.clone()) {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        let busy = self.busy.clone();
        let slots = self.slots.clone();
        let inflight_budget = self.inflight_budget.clone();
        let mut fetches = lock_or_recover(&self.fetches);
        // Forget the ones that are done.
        while fetches.try_join_next().is_some() {}
        let key_fail = id.0.clone();
        let full_fail = id.1;
        let events_fail = events.clone();
        fetches.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::fetch",
                async move {
                    let busy_guard = crate::reply_guard::ReplyOnDrop::new({
                        let busy = busy.clone();
                        let id = id.clone();
                        move || {
                            lock_or_recover(&busy).remove(&id);
                        }
                    });
                    #[cfg(not(target_family = "wasm"))]
                    let event = {
                        let _ = max_pixels;
                        let result = async {
                            let slot =
                                slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
                            load(&client, &media, size, full, inflight_budget.as_ref(), slot).await
                        }
                        .await;
                        drop(busy_guard);
                        let (key, full) = id;
                        MatrixEvent::Image { key, full, result }
                    };
                    #[cfg(target_family = "wasm")]
                    let event = {
                        let loaded = async {
                            let _slot = slots.acquire().await.map_err(|_| FAILED.to_owned())?;
                            load_browser(
                                &client,
                                &media,
                                size,
                                full,
                                max_pixels,
                                inflight_budget.as_ref(),
                            )
                            .await
                        }
                        .await;
                        drop(busy_guard);
                        let (key, full) = id;
                        match loaded {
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
                        }
                    };
                    let _ = events.send(event);
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::Image {
                        key: key_fail,
                        full: full_fail,
                        result: Err(FAILED.to_owned()),
                    });
                },
            )
            .await;
        });
    }
}

impl Media {
    /// Fetches the small square picture of a room or person; the outcome arrives as
    /// [`MatrixEvent::Avatar`] on native terminals, or [`MatrixEvent::AvatarBytes`] on
    /// the browser (header-checked compressed bytes decoded natively by the browser's
    /// `<img>` / `createImageBitmap`, never by Rust pixel decoders in wasm). `url` is its
    /// `mxc://` address.
    pub fn fetch_avatar(&self, url: String) {
        let id = (format!("avatar {url}"), false);
        if !lock_or_recover(&self.busy).insert(id.clone()) {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        let busy = self.busy.clone();
        // Their own, smaller budget: slow room pictures must not hold up the pictures
        // in the open chat.
        let slots = self.avatar_slots.clone();
        let mut fetches = lock_or_recover(&self.fetches);
        while fetches.try_join_next().is_some() {}
        let url_fail = url.clone();
        let events_fail = events.clone();
        fetches.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::avatar",
                async move {
                    let busy_guard = crate::reply_guard::ReplyOnDrop::new({
                        let busy = busy.clone();
                        let id = id.clone();
                        move || {
                            lock_or_recover(&busy).remove(&id);
                        }
                    });
                    #[cfg(not(target_family = "wasm"))]
                    let event = {
                        let result = async {
                            let slot =
                                slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
                            let decode_deadline =
                                std::time::Instant::now().checked_add(AVATAR_TIMEOUT);
                            match rt::timeout(
                                AVATAR_TIMEOUT,
                                load_avatar(&client, &url, decode_deadline, slot),
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(_) => Err(FAILED.to_owned()),
                            }
                        }
                        .await;
                        MatrixEvent::Avatar { url, result }
                    };
                    #[cfg(target_family = "wasm")]
                    let event = {
                        let loaded = async {
                            let _slot = slots.acquire().await.map_err(|_| FAILED.to_owned())?;
                            match rt::timeout(AVATAR_TIMEOUT, load_avatar_browser(&client, &url))
                                .await
                            {
                                Ok(result) => result,
                                Err(_) => Err(FAILED.to_owned()),
                            }
                        }
                        .await;
                        match loaded {
                            Ok(payload) => MatrixEvent::AvatarBytes {
                                url,
                                bytes: payload.bytes,
                                mime: payload.mime,
                                original: payload.original,
                            },
                            Err(reason) => MatrixEvent::Avatar {
                                url,
                                result: Err(reason),
                            },
                        }
                    };
                    drop(busy_guard);
                    let _ = events.send(event);
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::Avatar {
                        url: url_fail,
                        result: Err(FAILED.to_owned()),
                    });
                },
            )
            .await;
        });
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
        let answer = move |events: &crate::matrix::MatrixEventTx, key, result| {
            let _ = events.send(MatrixEvent::Animation {
                key,
                viewer,
                job,
                result,
            });
        };
        // The browser plays by its own decoder.
        #[cfg(target_family = "wasm")]
        {
            let _ = (media, size);
            answer(&self.events, key, Err(images::Refused::Failed));
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let client = self.client.clone();
            let events = self.events.clone();
            let slots = self.animation_slots.clone();
            let mut fetches = lock_or_recover(&self.fetches);
            while fetches.try_join_next().is_some() {}
            let key_fail = key.clone();
            let events_fail = events.clone();
            fetches.spawn(async move {
                crate::reply_guard::run_or_reply_on_panic(
                    "media::animation",
                    async move {
                        let result = async {
                            let slot = slots
                                .acquire_owned()
                                .await
                                .map_err(|_| images::Refused::Failed)?;
                            load_animation(&client, &media, size, job, slot).await
                        }
                        .await;
                        answer(&events, key, result.map(Box::new));
                    },
                    move || answer(&events_fail, key_fail, Err(images::Refused::Failed)),
                )
                .await;
            });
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
        let answer = move |events: &crate::matrix::MatrixEventTx, key, result| {
            let _ = events.send(MatrixEvent::BrowserAnim { key, result });
        };
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = (media, size, max_bytes);
            answer(&self.events, key, Err(images::BrowserAnimError::Invalid));
        }
        #[cfg(target_family = "wasm")]
        {
            if max_bytes == 0 || size.is_some_and(|declared| declared > max_bytes) {
                answer(&self.events, key, Err(images::BrowserAnimError::TooLarge));
                return;
            }
            let id = (format!("anim {key}"), false);
            if !lock_or_recover(&self.busy).insert(id.clone()) {
                return;
            }
            let client = self.client.clone();
            let events = self.events.clone();
            let busy = self.busy.clone();
            let anim_slots = self.anim_slots.clone();
            let inflight_budget = self.inflight_budget.clone();
            let mut fetches = lock_or_recover(&self.fetches);
            while fetches.try_join_next().is_some() {}
            let key_fail = key.clone();
            let events_fail = events.clone();
            fetches.spawn(async move {
                crate::reply_guard::run_or_reply_on_panic(
                    "media::browser_anim",
                    async move {
                        let busy_guard = crate::reply_guard::ReplyOnDrop::new({
                            let busy = busy.clone();
                            let id = id.clone();
                            move || {
                                lock_or_recover(&busy).remove(&id);
                            }
                        });
                        let result = async {
                            let _slot = anim_slots
                                .acquire()
                                .await
                                .map_err(|_| images::BrowserAnimError::Transient)?;
                            load_browser_anim(
                                &client,
                                &media,
                                size,
                                max_bytes,
                                inflight_budget.as_ref(),
                            )
                            .await
                        }
                        .await;
                        drop(busy_guard);
                        answer(&events, key, result);
                    },
                    move || {
                        answer(
                            &events_fail,
                            key_fail,
                            Err(images::BrowserAnimError::Transient),
                        )
                    },
                )
                .await;
            });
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
        let id = (format!("emote {url}"), false);
        if !lock_or_recover(&self.busy).insert(id.clone()) {
            return;
        }
        let client = self.client.clone();
        let events = self.events.clone();
        let busy = self.busy.clone();
        // Their own budget, like room pictures: a screen of new emoji must not hold up
        // the pictures in the chat or the room list.
        let slots = self.emote_slots.clone();
        let mut fetches = lock_or_recover(&self.fetches);
        while fetches.try_join_next().is_some() {}
        let url_fail = url.clone();
        let events_fail = events.clone();
        fetches.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::emote",
                async move {
                    let busy_guard = crate::reply_guard::ReplyOnDrop::new({
                        let busy = busy.clone();
                        let id = id.clone();
                        move || {
                            lock_or_recover(&busy).remove(&id);
                        }
                    });
                    #[cfg(not(target_family = "wasm"))]
                    let event = {
                        let result = async {
                            let slot =
                                slots.acquire_owned().await.map_err(|_| FAILED.to_owned())?;
                            let decode_deadline =
                                std::time::Instant::now().checked_add(AVATAR_TIMEOUT);
                            match rt::timeout(
                                AVATAR_TIMEOUT,
                                load_emote(&client, &url, decode_deadline, slot),
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(_) => Err(FAILED.to_owned()),
                            }
                        }
                        .await;
                        MatrixEvent::EmotePicture { url, result }
                    };
                    #[cfg(target_family = "wasm")]
                    let event = {
                        let loaded = async {
                            let _slot = slots.acquire().await.map_err(|_| FAILED.to_owned())?;
                            match rt::timeout(AVATAR_TIMEOUT, load_emote_browser(&client, &url))
                                .await
                            {
                                Ok(result) => result,
                                Err(_) => Err(FAILED.to_owned()),
                            }
                        }
                        .await;
                        match loaded {
                            Ok(payload) => MatrixEvent::EmoteBytes {
                                url,
                                bytes: payload.bytes,
                                mime: payload.mime,
                                original: payload.original,
                            },
                            Err(reason) => MatrixEvent::EmotePicture {
                                url,
                                result: Err(reason),
                            },
                        }
                    };
                    drop(busy_guard);
                    let _ = events.send(event);
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::EmotePicture {
                        url: url_fail,
                        result: Err(FAILED.to_owned()),
                    });
                },
            )
            .await;
        });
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
                    let work = save_to_dir(
                        &client,
                        &file.source,
                        dir,
                        file.name,
                        files::SAVE_MAX,
                        IDLE,
                    );
                    match rt::timeout(SAVE_CEILING, work).await {
                        Ok(result) => result.map(Saved::Path),
                        Err(_) => Err("the download took too long".to_owned()),
                    }
                }
                // The browser saves through its own downloads (`SaveTo::Download`).
                #[cfg(target_family = "wasm")]
                SaveTo::Dir(_) => Err("the browser saves through its downloads".to_owned()),
                SaveTo::Download => {
                    let name = file.name;
                    let limit = max_bytes.unwrap_or(files::LARGE_FILE);
                    let clean = files::safe_name(&name);
                    if let Some(size) = file.size
                        && let Some(reason) =
                            crate::upload::too_large_for_limit(&clean, size, limit)
                    {
                        Err(reason)
                    } else {
                        let (reserve, effective_limit) = budget_reservation(file.size, limit);
                        // Wait for shared byte budget outside the transfer timeout,
                        // bounded by `BUDGET_WAIT` (`R3-1`).
                        match acquire_budget(inflight_budget.as_ref(), reserve).await {
                            Err(BudgetError::TimedOut) => {
                                Err(format!("{clean}: {BUSY_DOWNLOAD} to finish"))
                            }
                            Err(BudgetError::Closed) => Err("the download failed".to_owned()),
                            Ok(_budget) => {
                                let work = async {
                                    // Its type goes by its beginning: a photo's header
                                    // may lie far into it.
                                    let downloaded = get_outside(
                                        &client,
                                        &file.source,
                                        effective_limit,
                                        IDLE,
                                        pieces::PIECE,
                                    )
                                    .await
                                    .map_err(|refused| {
                                        match classify_refused(
                                            refused,
                                            file.size,
                                            effective_limit,
                                            limit,
                                        ) {
                                            Refused::LargerThanDeclared {
                                                actual: Some(size),
                                                ..
                                            } => format!(
                                                "{clean} is larger than its sender declared ({})",
                                                human_size_up(size)
                                            ),
                                            Refused::LargerThanDeclared { actual: None, .. } => {
                                                format!(
                                                    "{clean} is larger than its sender declared"
                                                )
                                            }
                                            Refused::TooLarge(Some(size)) => {
                                                crate::upload::too_large_for_limit(
                                                    &clean, size, limit,
                                                )
                                                .unwrap_or_else(|| {
                                                    format!(
                                                        "{clean} is too large: the browser takes up to {}",
                                                        human_size_down(limit)
                                                    )
                                                })
                                            }
                                            Refused::TooLarge(None) => format!(
                                                "{clean} is too large: the browser takes up to {}",
                                                human_size_down(limit)
                                            ),
                                            Refused::Busy => {
                                                format!("{clean}: {BUSY_DOWNLOAD} to finish")
                                            }
                                            Refused::Failed => "the download failed".to_owned(),
                                        }
                                    })?;
                                    let hint = file
                                        .audio
                                        .as_ref()
                                        .and_then(|audio| audio.mime.as_deref())
                                        .or(file.mime.as_deref());
                                    to_download(&name, hint, downloaded, limit)
                                };
                                match rt::timeout(SAVE_TIMEOUT, work).await {
                                    Ok(result) => result,
                                    Err(_) => Err("the download took too long".to_owned()),
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    /// Runs `work` under `self.busy` with a drop guard and panic catch so a panic always
    /// clears `busy` and delivers [`MatrixEvent::FileSaved`].
    fn spawn_save_work<F>(&self, key: String, open: bool, work: F)
    where
        F: std::future::Future<Output = Result<Saved, String>>
            + matrix_sdk::SendOutsideWasm
            + 'static,
    {
        let id = (format!("save {key}"), true);
        if !lock_or_recover(&self.busy).insert(id.clone()) {
            return;
        }
        let events = self.events.clone();
        let events_fail = events.clone();
        let busy = self.busy.clone();
        let key_fail = key.clone();
        let mut fetches = lock_or_recover(&self.fetches);
        while fetches.try_join_next().is_some() {}
        fetches.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::save",
                async move {
                    let busy_guard = crate::reply_guard::ReplyOnDrop::new({
                        let busy = busy.clone();
                        let id = id.clone();
                        move || {
                            lock_or_recover(&busy).remove(&id);
                        }
                    });
                    let result = work.await;
                    drop(busy_guard);
                    let _ = events.send(MatrixEvent::FileSaved { key, open, result });
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::FileSaved {
                        key: key_fail,
                        open,
                        result: Err("the download failed".to_owned()),
                    });
                },
            )
            .await;
        });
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
    let uri = match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    };
    if is_verified_media_cache_uri(uri) {
        return Err(FAILED_DOWNLOAD.to_owned());
    }
    let local = is_local_send_queue_uri(uri);
    let cache_request = if local || matches!(source, MediaSource::Plain(_)) {
        Some(MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::File,
        })
    } else if let MediaSource::Encrypted(file) = source {
        verified_media_cache_request(file)
    } else {
        None
    };
    if let Some(request) = &cache_request {
        let kept = match client.media_store().lock().await {
            Ok(store) => store.get_media_content(request).await.ok().flatten(),
            Err(_) => None,
        };
        if let Some(bytes) = kept {
            if bytes.len() as u64 > limit {
                return Err(too_large(Some(bytes.len() as u64)));
            }
            return tokio::task::spawn_blocking(move || files::write_new(&dir, &name, &bytes))
                .await
                .map_err(|_| FAILED_WRITE.to_owned())?
                .map_err(|err| format!("{err}"));
        }
    }
    if local {
        return Err(FAILED_DOWNLOAD.to_owned());
    }
    let url = media_url(client, uri, None, true).map_err(refused)?;
    let response = match open_get(client, url, true, limit, idle)
        .await
        .map_err(refused)?
    {
        Some(response) => response,
        None => {
            let url = media_url(client, uri, None, false).map_err(refused)?;
            open_get(client, url, false, limit, idle)
                .await
                .map_err(refused)?
                .ok_or_else(|| FAILED_DOWNLOAD.to_owned())?
        }
    };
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
        let events = self.events.clone();
        let inflight_budget = self.inflight_budget.clone();
        let mut audio = lock_or_recover(&self.audio);
        audio.abort_all();
        while audio.try_join_next().is_some() {}
        let events_fail = events.clone();
        audio.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::audio",
                async move {
                    let result = match dir {
                        Some(dir) => {
                            match rt::timeout(AUDIO_TIMEOUT, load_audio(&client, &file, dir)).await
                            {
                                Ok(result) => result.map(Fetched::File),
                                Err(_) => Err("the download took too long".to_owned()),
                            }
                        }
                        None => {
                            // Reject declared-oversize audio before reserving shared budget.
                            if let Some(size) = file.size.filter(|size| *size > audio::MAX_FILE) {
                                Err(format!("too large to play here ({})", human_size_up(size)))
                            } else {
                                let (reserve, effective_limit) =
                                    budget_reservation(file.size, audio::MAX_FILE);
                                let reserve = reserve
                                    .saturating_add(cache_copy_allowance(true, effective_limit));
                                // Wait for shared byte budget outside the transfer timeout,
                                // bounded by `BUDGET_WAIT` (`R3-1`).
                                match acquire_budget(inflight_budget.as_ref(), reserve).await {
                                    Err(BudgetError::TimedOut) => {
                                        Err(format!("{BUSY_DOWNLOAD} to finish"))
                                    }
                                    Err(BudgetError::Closed) => {
                                        Err("the download failed".to_owned())
                                    }
                                    Ok(_budget) => {
                                        let work = load_audio_bytes_capped(
                                            &client,
                                            &file,
                                            effective_limit,
                                        );
                                        match rt::timeout(AUDIO_TIMEOUT, work).await {
                                            Ok(result) => result.map(Fetched::Bytes),
                                            Err(_) => Err("the download took too long".to_owned()),
                                        }
                                    }
                                }
                            }
                        }
                    };
                    let _ = events.send(MatrixEvent::AudioFetched { id, result });
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::AudioFetched {
                        id,
                        result: Err("the download failed".to_owned()),
                    });
                },
            )
            .await;
        });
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
        let client = self.client.clone();
        let events = self.events.clone();
        let inflight_budget = self.inflight_budget.clone();
        let mut video = lock_or_recover(&self.video);
        video.abort_all();
        while video.try_join_next().is_some() {}
        let events_fail = events.clone();
        video.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::video",
                async move {
                    let result = if file.size.is_some_and(|size| size > max_bytes) {
                        Err(crate::video::FetchError::TooLarge)
                    } else {
                        let (reserve, effective_limit) = budget_reservation(file.size, max_bytes);
                        // Wait for shared byte budget outside the transfer timeout,
                        // bounded by `BUDGET_WAIT` (`R3-1`).
                        match acquire_budget(inflight_budget.as_ref(), reserve).await {
                            Err(BudgetError::TimedOut) => Err(crate::video::FetchError::Busy),
                            Err(BudgetError::Closed) => Err(crate::video::FetchError::Failed),
                            Ok(_budget) => {
                                let work =
                                    load_video_capped(&client, &file, effective_limit, max_bytes);
                                match rt::timeout(VIDEO_TIMEOUT, work).await {
                                    Ok(result) => result,
                                    Err(_) => Err(crate::video::FetchError::TimedOut),
                                }
                            }
                        }
                    };
                    let _ = events.send(MatrixEvent::VideoFetched { id, result });
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::VideoFetched {
                        id,
                        result: Err(crate::video::FetchError::Failed),
                    });
                },
            )
            .await;
        });
    }

    /// Gives up the download of the video to play, if one is on its way.
    pub fn cancel_video(&self) {
        lock_or_recover(&self.video).abort_all();
    }
}

/// A video message's file (decrypted), at most `effective_limit` bytes (under platform
/// `hard_cap`), without storing the downloaded copy back into the SDK's cache.
async fn load_video_capped(
    client: &Client,
    file: &Attachment,
    effective_limit: u64,
    hard_cap: u64,
) -> Result<Content, crate::video::FetchError> {
    if file.size.is_some_and(|size| size > hard_cap) {
        return Err(crate::video::FetchError::TooLarge);
    }
    get_outside(
        client,
        &file.source,
        effective_limit,
        IDLE,
        files::CONTENT_HEAD,
    )
    .await
    .map(Content::from)
    .map_err(
        |refused| match classify_refused(refused, file.size, effective_limit, hard_cap) {
            Refused::LargerThanDeclared { .. } => crate::video::FetchError::LargerThanDeclared,
            Refused::TooLarge(_) => crate::video::FetchError::TooLarge,
            Refused::Busy => crate::video::FetchError::Busy,
            Refused::Failed => crate::video::FetchError::Failed,
        },
    )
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
    let (reserve, effective_limit, hard_cap, size_hint) = match max_bytes {
        Some(cap) => {
            if let Some(size) = declared_size.filter(|size| *size > cap) {
                return Err(Refused::TooLarge(Some(size)));
            }
            let (reserve, effective_limit) = budget_reservation(declared_size, cap);
            (reserve, effective_limit, cap, declared_size)
        }
        None => {
            // Cap soft pre-reserve when native forwards have no ceiling so a hostile
            // multi-GB `info.size` cannot trigger a huge upfront allocation without
            // Content-Length.
            let hint = declared_size.map(|size| size.min(files::LARGE_FILE));
            (0, u64::MAX, u64::MAX, hint)
        }
    };
    let _permit = if max_bytes.is_some() {
        acquire_budget(budget, reserve)
            .await
            .map_err(|err| match err {
                BudgetError::TimedOut => Refused::Busy,
                BudgetError::Closed => Refused::Failed,
            })?
    } else {
        None
    };
    let work = get_within(
        client,
        source,
        None,
        effective_limit,
        size_hint,
        false,
        idle,
    );
    match rt::timeout(timeout, work).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(refused)) => Err(classify_refused(
            refused,
            declared_size,
            effective_limit,
            hard_cap,
        )),
        Err(_) => Err(Refused::Failed),
    }
}

impl Media {
    /// As [`Media::fetch_audio`], for a sound that is to be transcribed: beside what is
    /// fetched to be played, and beside others of its kind. The outcome arrives as
    /// [`MatrixEvent::SpeechFetched`]; a download given up is not answered.
    pub fn fetch_speech(&self, id: u64, file: Attachment, dir: PathBuf) {
        let client = self.client.clone();
        let events = self.events.clone();
        let mut speech = lock_or_recover(&self.speech);
        let (tasks, handles) = &mut *speech;
        while tasks.try_join_next().is_some() {}
        handles.retain(|_, handle| !handle.is_finished());
        let events_fail = events.clone();
        let handle = tasks.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(
                "media::speech",
                async move {
                    let result =
                        match rt::timeout(AUDIO_TIMEOUT, load_audio(&client, &file, dir)).await {
                            Ok(result) => result,
                            Err(_) => Err("the download took too long".to_owned()),
                        };
                    let _ = events.send(MatrixEvent::SpeechFetched { id, result });
                },
                move || {
                    let _ = events_fail.send(MatrixEvent::SpeechFetched {
                        id,
                        result: Err("the download failed".to_owned()),
                    });
                },
            )
            .await;
        });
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

/// The bytes of a voice or audio message (decrypted), at most `limit` (up to
/// [`audio::MAX_FILE`]).
async fn load_audio_bytes_capped(
    client: &Client,
    file: &Attachment,
    limit: u64,
) -> Result<Vec<u8>, String> {
    // Saves a request when the sender is honest about a large file.
    if let Some(size) = file.size.filter(|size| *size > audio::MAX_FILE) {
        // Rounded up: over the limit, never read as it.
        return Err(format!("too large to play here ({})", human_size_up(size)));
    }
    let limit = limit.min(audio::MAX_FILE);
    get_with_cache_hint(client, &file.source, None, limit, file.size, true)
        .await
        .map_err(
            |refused| match classify_refused(refused, file.size, limit, audio::MAX_FILE) {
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
        )
}

/// The bytes of a voice or audio message (decrypted), at most [`audio::MAX_FILE`].
async fn load_audio_bytes(client: &Client, file: &Attachment) -> Result<Vec<u8>, String> {
    load_audio_bytes_capped(client, file, audio::MAX_FILE).await
}

/// The file of a voice or audio message, in a private file of its own in `dir`.
async fn load_audio(client: &Client, file: &Attachment, dir: PathBuf) -> Result<TempAudio, String> {
    let bytes = load_audio_bytes(client, file).await?;
    let mime = file.audio.as_ref().and_then(|meta| meta.mime.clone());
    #[cfg(not(target_family = "wasm"))]
    let created =
        tokio::task::spawn_blocking(move || TempAudio::create(&dir, mime.as_deref(), &bytes)).await;
    // The browser has the page's thread only: the work is done in place.
    #[cfg(target_family = "wasm")]
    let created = Ok::<_, rt::JoinError>(TempAudio::create(&dir, mime.as_deref(), &bytes));
    created
        .map_err(|_| "it could not be put into a file".to_owned())?
        .map_err(|err| {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not write a sound to play");
            "it could not be put into a file".to_owned()
        })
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
        .map_err(|()| "took too long to load".to_owned())?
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
    let bytes = match get_timed_budgeted(
        client,
        &media.full,
        None,
        MAX_DOWNLOAD,
        size,
        MAX_DOWNLOAD,
        None,
        &mut deadline,
    )
    .await
    {
        TimedGet::Ok(bytes) => bytes,
        TimedGet::Refused(Refused::TooLarge(_)) => return Err(images::Refused::TooMuch),
        TimedGet::Refused(_) | TimedGet::TimedOut | TimedGet::Busy => {
            return Err(images::Refused::Failed);
        }
    };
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
    let bytes = match get_timed_budgeted(
        client,
        &media.full,
        None,
        max_bytes,
        size,
        max_bytes,
        budget,
        &mut deadline,
    )
    .await
    {
        TimedGet::Ok(bytes) => bytes,
        TimedGet::Refused(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. }) => {
            return Err(images::BrowserAnimError::TooLarge);
        }
        TimedGet::Refused(Refused::Busy | Refused::Failed)
        | TimedGet::TimedOut
        | TimedGet::Busy => {
            return Err(images::BrowserAnimError::Transient);
        }
    };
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

/// Header-verified compressed avatar bytes for browser-native `<img>` / `createImageBitmap`
/// rendering (zero Rust pixel decoding in wasm).
#[cfg(any(target_family = "wasm", test))]
struct BrowserAvatarPayload {
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
}

#[cfg(any(target_family = "wasm", test))]
fn validate_browser_avatar(bytes: Vec<u8>) -> Result<BrowserAvatarPayload, String> {
    let header = images::check_browser_avatar_header(&bytes)?;
    Ok(BrowserAvatarPayload {
        bytes,
        mime: header.mime,
        original: header.oriented_dimensions,
    })
}

/// Downloads a square avatar thumbnail (or the file itself where the server has none)
/// under [`AVATAR_DOWNLOAD`].
async fn download_avatar_bytes(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    let source = MediaSource::Plain(<&MxcUri>::from(url).to_owned());
    let thumb = Some(Thumb::crop(AVATAR_PIXELS));
    match get(client, &source, thumb, AVATAR_DOWNLOAD).await {
        Ok(bytes) => Ok(bytes),
        // A thumbnail over the limit means the file is too: no second try.
        Err(refused @ (Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })) => {
            Err(refused.reason())
        }
        Err(Refused::Failed | Refused::Busy) => get(client, &source, None, AVATAR_DOWNLOAD)
            .await
            .map_err(|refused| refused.reason()),
    }
}

/// A square thumbnail from the server; the file itself where the server has none.
#[cfg(not(target_family = "wasm"))]
async fn load_avatar(
    client: &Client,
    url: &str,
    decode_deadline: Option<std::time::Instant>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<Decoded, String> {
    let bytes = download_avatar_bytes(client, url).await?;
    spawn_blocking_holding_slot(slot, move || {
        images::decode_avatar_within(&bytes, decode_deadline)
    })
    .await
    .map_err(|_| FAILED.to_owned())?
}

/// Browser avatar fetch: verifies only the image header (`imagesize`, no Rust pixel decode)
/// so the browser decodes the compressed bytes natively off wasm linear memory.
#[cfg(target_family = "wasm")]
async fn load_avatar_browser(client: &Client, url: &str) -> Result<BrowserAvatarPayload, String> {
    let bytes = download_avatar_bytes(client, url).await?;
    validate_browser_avatar(bytes)
}

/// Downloads a custom emoji thumbnail (scaled rather than cropped so a wide one stays
/// whole), falling back to the file itself under [`EMOTE_DOWNLOAD`] where the server has
/// none.
async fn download_emote_bytes(client: &Client, url: &str) -> Result<Vec<u8>, String> {
    let source = MediaSource::Plain(<&MxcUri>::from(url).to_owned());
    let thumb = Some(Thumb::scale(EMOTE_PIXELS));
    match get(client, &source, thumb, EMOTE_DOWNLOAD).await {
        Ok(bytes) => Ok(bytes),
        Err(refused @ (Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })) => {
            Err(refused.reason())
        }
        Err(Refused::Failed | Refused::Busy) => get(client, &source, None, EMOTE_DOWNLOAD)
            .await
            .map_err(|refused| refused.reason()),
    }
}

/// A custom emoji: a thumbnail from the server, scaled rather than cut so a wide one
/// stays whole; the file itself (under the same limit) where the server has none.
#[cfg(not(target_family = "wasm"))]
async fn load_emote(
    client: &Client,
    url: &str,
    decode_deadline: Option<std::time::Instant>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<Decoded, String> {
    let bytes = download_emote_bytes(client, url).await?;
    spawn_blocking_holding_slot(slot, move || {
        images::decode_within(&bytes, EMOTE_PIXELS, decode_deadline)
    })
    .await
    .map_err(|_| FAILED.to_owned())?
}

/// Browser custom emoji fetch: verifies only the image header (`imagesize`, no Rust pixel
/// decode) so the browser decodes compressed bytes natively off wasm linear memory.
#[cfg(target_family = "wasm")]
async fn load_emote_browser(client: &Client, url: &str) -> Result<BrowserAvatarPayload, String> {
    let bytes = download_emote_bytes(client, url).await?;
    validate_browser_avatar(bytes)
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

    let uri = address(source);
    let url = media_url(client, uri, thumbnail, true)?;
    let bytes = match bounded_get_idle(client, url, true, limit, size_hint, idle).await? {
        Some(bytes) => bytes,
        None => {
            let url = media_url(client, uri, thumbnail, false)?;
            bounded_get_idle(client, url, false, limit, size_hint, idle)
                .await?
                .ok_or(Refused::Failed)?
        }
    };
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
    let uri = address(source);
    let url = media_url(client, uri, None, true)?;
    let answer = match open_get(client, url, true, limit, idle).await? {
        Some(answer) => answer,
        None => {
            let url = media_url(client, uri, None, false)?;
            open_get(client, url, false, limit, idle)
                .await?
                .ok_or(Refused::Failed)?
        }
    };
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
    let url = media_url(client, &file.url, None, true)?;
    let bytes = match bounded_get_idle(client, url, true, limit, None, IDLE).await? {
        Some(bytes) => bytes,
        None => {
            let url = media_url(client, &file.url, None, false)?;
            bounded_get_idle(client, url, false, limit, None, IDLE)
                .await?
                .ok_or(Refused::Failed)?
        }
    };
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
        let mut source = InPlaceRead {
            eof: Arc::new(AtomicBool::new(false)),
        };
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
    let mut source = InPlaceRead {
        eof: Arc::new(AtomicBool::new(false)),
    };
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

enum TimedGet {
    Ok(Vec<u8>),
    Refused(Refused),
    TimedOut,
    Busy,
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

/// Acquires `reserve` from `budget` *outside* `deadline`, then runs a single bounded
/// `get_with_cache_hint` charging only transfer/decrypt time against `deadline` (`M-1`,
/// `downloads N1`). Dropping the permit on return guarantees no fallback step ever holds
/// one permit while waiting for another.
#[expect(
    clippy::too_many_arguments,
    reason = "internal picture step helper sharing budget and single deadline"
)]
async fn get_timed_budgeted(
    client: &Client,
    source: &MediaSource,
    thumbnail: Option<Thumb>,
    limit: u64,
    size_hint: Option<u64>,
    reserve: u64,
    budget: Option<&ByteBudget>,
    deadline: &mut TimeoutBudget,
) -> TimedGet {
    let _permit = match acquire_budget(budget, reserve).await {
        Ok(permit) => permit,
        Err(BudgetError::TimedOut) => return TimedGet::Busy,
        Err(BudgetError::Closed) => return TimedGet::Refused(Refused::Failed),
    };
    let work = get_with_cache_hint(client, source, thumbnail, limit, size_hint, true);
    match deadline.run(work).await {
        Ok(Ok(bytes)) => TimedGet::Ok(bytes),
        Ok(Err(refused)) => TimedGet::Refused(refused),
        Err(()) => TimedGet::TimedOut,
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
    if fetch_small_file_directly(browser, size, full) {
        let (reserve, effective_limit) = if budget.is_some() {
            let (res, lim) = budget_reservation(size, SMALL_FILE_LIMIT);
            (res.saturating_add(cache_copy_allowance(true, lim)), lim)
        } else {
            (SMALL_FILE_LIMIT, SMALL_FILE_LIMIT)
        };
        match get_timed_budgeted(
            client,
            &media.full,
            None,
            effective_limit,
            size,
            reserve,
            budget,
            deadline,
        )
        .await
        {
            TimedGet::Ok(bytes) => {
                return Ok(DownloadedBytes {
                    bytes,
                    from_full: true,
                });
            }
            TimedGet::TimedOut => return Err("took too long to load".to_owned()),
            TimedGet::Busy => return Err(BUSY_DOWNLOAD.to_owned()),
            TimedGet::Refused(_) => {}
        }
    }
    let encrypted = matches!(media.full, MediaSource::Encrypted(_));
    let budgeted = budget.is_some();
    let (server_thumb_reserve, server_thumb_limit) = server_thumb_limits(budgeted);
    match thumbnail_plan(
        browser,
        full,
        media.thumbnail.is_some(),
        encrypted,
        browser_target,
    ) {
        ThumbnailPlan::SenderThumbnail => {
            if let Some((thumbnail, thumb_size)) = &media.thumbnail
                && let Some((thumb_reserve, thumb_limit)) =
                    sender_thumb_limits(*thumb_size, budgeted)
            {
                match get_timed_budgeted(
                    client,
                    thumbnail,
                    None,
                    thumb_limit,
                    *thumb_size,
                    thumb_reserve,
                    budget,
                    deadline,
                )
                .await
                {
                    TimedGet::Ok(bytes) => {
                        return Ok(DownloadedBytes {
                            bytes,
                            from_full: false,
                        });
                    }
                    TimedGet::TimedOut => return Err("took too long to load".to_owned()),
                    TimedGet::Busy => return Err(BUSY_DOWNLOAD.to_owned()),
                    TimedGet::Refused(_) => {}
                }
            }
            if !encrypted && !full {
                let pixels = Some(Thumb::scale(
                    browser_target.unwrap_or_else(|| pixel_limit(browser, false)),
                ));
                match get_timed_budgeted(
                    client,
                    &media.full,
                    pixels,
                    server_thumb_limit,
                    None,
                    server_thumb_reserve,
                    budget,
                    deadline,
                )
                .await
                {
                    TimedGet::Ok(bytes) => {
                        return Ok(DownloadedBytes {
                            bytes,
                            from_full: false,
                        });
                    }
                    TimedGet::TimedOut => return Err("took too long to load".to_owned()),
                    TimedGet::Busy => return Err(BUSY_DOWNLOAD.to_owned()),
                    TimedGet::Refused(_) => {}
                }
            }
        }
        ThumbnailPlan::ServerThumbnail(target) => {
            let pixels = Some(Thumb::scale(target));
            match get_timed_budgeted(
                client,
                &media.full,
                pixels,
                server_thumb_limit,
                None,
                server_thumb_reserve,
                budget,
                deadline,
            )
            .await
            {
                TimedGet::Ok(bytes) => {
                    return Ok(DownloadedBytes {
                        bytes,
                        from_full: false,
                    });
                }
                TimedGet::TimedOut => return Err("took too long to load".to_owned()),
                TimedGet::Busy => return Err(BUSY_DOWNLOAD.to_owned()),
                TimedGet::Refused(_) => {}
            }
            if (!full || browser)
                && let Some((thumbnail, thumb_size)) = &media.thumbnail
                && let Some((thumb_reserve, thumb_limit)) =
                    sender_thumb_limits(*thumb_size, budgeted)
            {
                match get_timed_budgeted(
                    client,
                    thumbnail,
                    None,
                    thumb_limit,
                    *thumb_size,
                    thumb_reserve,
                    budget,
                    deadline,
                )
                .await
                {
                    TimedGet::Ok(bytes) => {
                        return Ok(DownloadedBytes {
                            bytes,
                            from_full: false,
                        });
                    }
                    TimedGet::TimedOut => return Err("took too long to load".to_owned()),
                    TimedGet::Busy => return Err(BUSY_DOWNLOAD.to_owned()),
                    TimedGet::Refused(_) => {}
                }
            }
        }
        ThumbnailPlan::FullOnly => {}
    }
    // Saves a request when the sender is honest about a large file.
    if let Some(size) = size.filter(|size| *size > MAX_DOWNLOAD) {
        return Err(Refused::TooLarge(Some(size)).reason());
    }
    let (reserve, effective_limit) = if budgeted {
        let (res, lim) = budget_reservation(size, MAX_DOWNLOAD);
        (res.saturating_add(cache_copy_allowance(true, lim)), lim)
    } else {
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    };
    match get_timed_budgeted(
        client,
        &media.full,
        None,
        effective_limit,
        size,
        reserve,
        budget,
        deadline,
    )
    .await
    {
        TimedGet::Ok(bytes) => Ok(DownloadedBytes {
            bytes,
            from_full: true,
        }),
        TimedGet::Refused(refused) => {
            Err(classify_refused(refused, size, effective_limit, MAX_DOWNLOAD).reason())
        }
        TimedGet::TimedOut => Err("took too long to load".to_owned()),
        TimedGet::Busy => Err(BUSY_DOWNLOAD.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::attachment::AttachmentConfig;
    use matrix_sdk::config::SyncSettings;

    use super::*;
    use crate::matrix::{MatrixCmd, spawn};
    use crate::model::ImageSource;
    use crate::paths::Paths;

    /// A web server for one test: answers by the last part of the path.
    /// `sent` counts the body bytes it managed to write for `/endless`.
    async fn serve(sent: Arc<std::sync::atomic::AtomicU64>) -> Client {
        serve_with(sent, Vec::new()).await
    }

    /// Like [`serve`]; `/secret` answers with `secret`, `/tampered` with a damaged copy.
    async fn serve_with(sent: Arc<std::sync::atomic::AtomicU64>, secret: Vec<u8>) -> Client {
        serve_on(sent, secret, None).await
    }

    /// Like [`serve_with`], for a client whose requests have `config` (its timeout).
    /// `/drip` sends 40 KiB, 8 KiB every 600 ms; `/trickle` 40 bytes, one every 100 ms;
    /// `/stall` sends its head and 10 bytes of 4 KiB, then nothing, with the connection
    /// kept open.
    async fn serve_on(
        sent: Arc<std::sync::atomic::AtomicU64>,
        secret: Vec<u8>,
        config: Option<matrix_sdk::config::RequestConfig>,
    ) -> Client {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let sent = sent.clone();
                let secret = secret.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8_lossy(&request).into_owned();
                    let path = request.split(' ').nth(1).unwrap_or("");
                    let path = path.split('?').next().unwrap_or("").to_owned();
                    let with_token = request.to_lowercase().contains("authorization: bearer");
                    let head = |status: &str, extra: &str| {
                        format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n")
                    };
                    if path.ends_with("/small") {
                        let _ = socket
                            .write_all(head("200 OK", "Content-Length: 5\r\n").as_bytes())
                            .await;
                        let _ = socket.write_all(b"hello").await;
                    } else if path.ends_with("/secret") || path.ends_with("/tampered") {
                        let mut body = secret;
                        if path.ends_with("/tampered") {
                            body[7] ^= 1;
                        }
                        let extra = format!("Content-Length: {}\r\n", body.len());
                        let _ = socket.write_all(head("200 OK", &extra).as_bytes()).await;
                        let _ = socket.write_all(&body).await;
                    } else if path.ends_with("/old") && path.contains("/media/v3/") {
                        // Only at the address of a server without authenticated media.
                        let _ = socket
                            .write_all(head("200 OK", "Content-Length: 3\r\n").as_bytes())
                            .await;
                        let _ = socket.write_all(b"old").await;
                    } else if path.ends_with("/drip") {
                        let extra = "Content-Length: 40960\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                        for _ in 0..5 {
                            if socket.write_all(&[b'd'; 8192]).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(600)).await;
                        }
                    } else if path.ends_with("/pause") {
                        // The first piece at once, the second after 0.2 s, the third
                        // after 1.7 s.
                        let extra = "Content-Length: 24576\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                        for wait in [0, 200, 1500] {
                            tokio::time::sleep(Duration::from_millis(wait)).await;
                            if socket.write_all(&[b'p'; 8192]).await.is_err() {
                                return;
                            }
                        }
                    } else if path.ends_with("/trickle") {
                        let extra = "Content-Length: 40\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                        for _ in 0..40 {
                            if socket.write_all(b"t").await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    } else if path.ends_with("/stall") {
                        let extra = "Content-Length: 4096\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                        let _ = socket.write_all(b"0123456789").await;
                        std::future::pending::<()>().await;
                    } else if path.ends_with("/declared") {
                        // Says how large it is; the body must never be asked for.
                        let extra = "Content-Length: 999999999\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    } else if path.ends_with("/endless") {
                        // Does not say, and goes on for 256 MB if allowed to.
                        let extra = "Transfer-Encoding: chunked\r\n";
                        let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                        let block = vec![b'x'; 64 * 1024];
                        for _ in 0..4096 {
                            let framed = [b"10000\r\n", block.as_slice(), b"\r\n"].concat();
                            if socket.write_all(&framed).await.is_err() {
                                return;
                            }
                            sent.fetch_add(block.len() as u64, Ordering::SeqCst);
                        }
                    } else if path.ends_with("/token") {
                        let status = if with_token {
                            "200 OK"
                        } else {
                            "403 Forbidden"
                        };
                        let extra = "Content-Length: 0\r\n";
                        let _ = socket.write_all(head(status, extra).as_bytes()).await;
                    } else {
                        let extra = "Content-Length: 0\r\n";
                        let _ = socket
                            .write_all(head("404 Not Found", extra).as_bytes())
                            .await;
                    }
                });
            }
        });
        let mut builder = Client::builder().homeserver_url(format!("http://{address}"));
        if let Some(config) = config {
            builder = builder.request_config(config);
        }
        builder.build().await.unwrap()
    }

    /// A download that is slow but steady is not cut off by the client's timeout for
    /// API requests (30 s in the app, 2 s here: it used to apply to the whole body), and
    /// one that stalls ends after the idle limit, not after any total.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_download_goes_on_and_a_stalled_one_ends_when_idle() {
        const LIMIT: u64 = 1024 * 1024;
        let config = matrix_sdk::config::RequestConfig::new().timeout(Duration::from_secs(2));
        let client = serve_on(Arc::default(), Vec::new(), Some(config)).await;
        let url = |name: &str| client.homeserver().join(name).unwrap();

        // Over several idle times, each with progress.
        let began = crate::time::Instant::now();
        let slow = bounded_get_idle(
            &client,
            url("drip"),
            false,
            LIMIT,
            None,
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(slow, Ok(Some(vec![b'd'; 40960])));
        // Longer than the client's timeout allows.
        assert!(
            began.elapsed() > Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );

        let began = crate::time::Instant::now();
        let stalled = bounded_get_idle(
            &client,
            url("stall"),
            false,
            LIMIT,
            None,
            Duration::from_millis(400),
        )
        .await;
        assert_eq!(stalled, Err(Refused::Failed));
        let took = began.elapsed();
        assert!(
            took < Duration::from_millis(1500),
            "a stalled download ends when idle, not at the client's timeout: {took:?}"
        );
    }

    /// A download that brings a byte now and then is given up like one that brings
    /// nothing: progress is counted in [`PROGRESS`] bytes, not in pieces. Before, each
    /// piece put the end off again, and a server could hold a download for ever.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_download_that_brings_a_byte_now_and_then_is_given_up_when_idle() {
        let client = serve_on(Arc::default(), Vec::new(), None).await;
        let url = client.homeserver().join("trickle").unwrap();
        let began = crate::time::Instant::now();
        let trickled =
            bounded_get_idle(&client, url, false, 1024, None, Duration::from_millis(400)).await;
        assert_eq!(trickled, Err(Refused::Failed));
        let took = began.elapsed();
        assert!(took < Duration::from_millis(1500), "{took:?}");
    }

    /// The browser's downloads and its player get a file as every other download does:
    /// from the server's new address or the old one, never more than the limit, whatever
    /// the server says, and given up when it stalls. It lies outside the app's memory.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_for_the_browser_comes_from_the_server_with_its_limits() {
        use std::sync::atomic::AtomicU64;

        const LIMIT: u64 = 1024 * 1024;
        let sent = Arc::new(AtomicU64::new(0));
        let client = serve(sent.clone()).await;
        let get = async |name: &str, limit: u64| {
            let source = MediaSource::Plain(format!("mxc://example.org/{name}").into());
            get_outside(&client, &source, limit, Duration::from_millis(400), 64)
                .await
                .map(Content::from)
        };

        let small = get("small", 5).await.unwrap();
        assert!(matches!(small, Content::Held(_)));
        assert_eq!(small.to_vec(), b"hello");
        assert_eq!(get("small", 4).await, Err(Refused::TooLarge(Some(5))));
        // A server that knows the old address only.
        assert_eq!(get("old", LIMIT).await.unwrap().to_vec(), b"old");
        assert_eq!(get("neither", LIMIT).await, Err(Refused::Failed));

        assert_eq!(
            get("declared", LIMIT).await,
            Err(Refused::TooLarge(Some(999_999_999)))
        );
        assert_eq!(get("endless", LIMIT).await, Err(Refused::TooLarge(None)));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = sent.load(Ordering::SeqCst);
        assert!((LIMIT..32 * LIMIT).contains(&sent), "{sent}");

        // Nothing, or a byte now and then.
        assert_eq!(get("stall", LIMIT).await, Err(Refused::Failed));
        assert_eq!(get("trickle", LIMIT).await, Err(Refused::Failed));
    }

    /// An encrypted file is saved and played only with its check sum, and says what it
    /// says today when that does not fit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tampered_file_is_neither_saved_nor_played_in_the_browser() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let plain: Vec<u8> = (0..DECRYPT_CHUNK + 500).map(|n| (n % 251) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        let size = secret.len() as u64;
        let client = serve_with(Arc::default(), secret).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, tx);
        let file = |name: &str| Attachment {
            key: name.to_owned(),
            name: "clip.mp4".to_owned(),
            kind: crate::model::MediaKind::Video,
            source: Box::new(MediaSource::Encrypted(Box::new(EncryptedFile::new(
                format!("mxc://example.org/{name}").into(),
                keys.encryption_info.clone(),
                keys.hashes.clone(),
            )))),
            size: Some(size),
            mime: Some("video/mp4".to_owned()),
            audio: None,
            gif_loop: false,
        };
        let mut next = async || {
            tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap()
        };

        for (name, comes) in [("secret", true), ("tampered", false)] {
            media.save(file(name), SaveTo::Download, false, None);
            let MatrixEvent::FileSaved { result, .. } = next().await else {
                panic!("not the answer to a save");
            };
            media.fetch_video(7, file(name), files::LARGE_FILE);
            let MatrixEvent::VideoFetched { result: video, .. } = next().await else {
                panic!("not the answer to a video");
            };
            if comes {
                let Ok(Saved::Bytes { data, .. }) = result else {
                    panic!("expected Saved::Bytes, got {result:?}");
                };
                assert!(matches!(data, Content::Held(_)));
                assert!(data.to_vec() == plain);
                assert!(video.unwrap().to_vec() == plain);
            } else {
                assert_eq!(result, Err("the download failed".to_owned()));
                assert_eq!(video, Err(crate::video::FetchError::Failed));
            }
        }
    }

    /// What the SDK's store has (the echo of a file being sent, a small file) is handed
    /// out as its bytes; the server is not asked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_from_the_store_is_handed_out_as_its_bytes() {
        let client = serve(Arc::default()).await;
        for address in [
            "mxc://send-queue.localhost/echo",
            // The server does not know it.
            "mxc://example.org/kept",
        ] {
            let source = MediaSource::Plain(address.into());
            let request = MediaRequestParameters {
                source: source.clone(),
                format: MediaFormat::File,
            };
            let get = async |limit: u64| {
                get_outside(&client, &source, limit, IDLE, 64)
                    .await
                    .map(Content::from)
            };
            assert_eq!(get(100).await, Err(Refused::Failed), "{address}");
            client
                .media_store()
                .lock()
                .await
                .unwrap()
                .add_media_content(&request, b"kept".to_vec(), IgnoreMediaRetentionPolicy::Yes)
                .await
                .unwrap();
            assert_eq!(get(100).await, Ok(Content::Bytes(b"kept".to_vec())));
            assert_eq!(get(3).await, Err(Refused::TooLarge(Some(4))), "{address}");
        }
    }

    /// A download is of the page's own origin, so its type goes by the app's rules and not
    /// by the sender's word, however it came: a page or a drawing with a script in it is
    /// bytes to save.
    #[test]
    fn a_file_that_says_it_is_a_page_gets_no_type_a_browser_would_run() {
        let page = b"<html><script>alert(1)</script></html>".to_vec();
        let drawing = b"<svg xmlns='http://www.w3.org/2000/svg' onload='alert(1)'/>".to_vec();
        // JPEG magic and nothing behind it.
        let no_photo = [&[0xff, 0xd8, 0xff][..], &page].concat();
        for says in [
            "text/html",
            "image/svg+xml",
            "application/xhtml+xml",
            "audio/html",
            "TEXT/HTML; charset=utf-8",
        ] {
            for (name, bytes) in [
                ("invoice.html", &page),
                ("invoice.htm", &page),
                ("drawing.svg", &drawing),
                ("photo", &no_photo),
                ("photo.html", &no_photo),
                // By these names nothing is known: they read as text, and are called that,
                // or bytes if the sender calls them a sound of that kind.
                ("invoice", &page),
                ("invoice.xhtml", &page),
            ] {
                let as_text = matches!(name, "invoice" | "invoice.xhtml") && says != "audio/html";
                let expected = if as_text {
                    "text/plain"
                } else {
                    "application/octet-stream"
                };
                for downloaded in [
                    Downloaded::Kept(bytes.clone()),
                    Downloaded::Checked(Checked::of(bytes)),
                ] {
                    let Ok(Saved::Bytes { mime, .. }) =
                        to_download(name, Some(says), downloaded, files::LARGE_FILE)
                    else {
                        panic!("not a download");
                    };
                    assert_eq!(mime, expected, "{name} says {says}");
                }
            }
        }
    }

    /// A photo's header can lie behind hundreds of kilobytes of what the camera wrote, and
    /// what looks like text at first can be anything: the type of a file that came in
    /// pieces is the one its bytes give.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_type_of_a_download_goes_by_more_than_its_first_bytes() {
        let mut photo = Vec::new();
        images::demo_picture(8, 8)
            .write_to(
                &mut std::io::Cursor::new(&mut photo),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        // Behind the start of the image: segments of 60 kB for the app that made it.
        let mut segment = vec![0xff, 0xef, 0xea, 0x60];
        segment.resize(2 + 60_000, b'x');
        let padding = segment.repeat(5);
        photo.splice(2..2, padding);
        let mut binary = vec![b'a'; 5000];
        binary.push(0);

        for (bytes, expected) in [(photo, "image/jpeg"), (binary, "application/octet-stream")] {
            assert_eq!(crate::upload::download_mime("IMG", &bytes, None), expected);
            let client = serve_with(Arc::default(), bytes.clone()).await;
            let (tx, mut rx) = crate::matrix::matrix_event_channel();
            let media = Media::new(client, tx);
            let file = Attachment {
                key: "file".to_owned(),
                name: "IMG".to_owned(),
                kind: crate::model::MediaKind::File,
                source: Box::new(MediaSource::Plain("mxc://example.org/secret".into())),
                size: None,
                mime: Some("text/html".to_owned()),
                audio: None,
                gif_loop: false,
            };
            media.save(file, SaveTo::Download, false, None);
            let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap();
            let Some(MatrixEvent::FileSaved {
                result: Ok(Saved::Bytes { mime, data, .. }),
                ..
            }) = event
            else {
                panic!("not a download");
            };
            assert_eq!(mime, expected);
            assert!(data.to_vec() == bytes);
        }
    }

    /// The time the writer takes (a slow disk) is not the network's idling: a download
    /// that waited on its writer for longer than the idle time goes on. Before, the end
    /// was set when the bytes came, and had passed when the disk took them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_download_that_waits_on_a_slow_disk_is_not_given_up_as_idle() {
        let client = serve_on(Arc::default(), Vec::new(), None).await;
        let url = client.homeserver().join("pause").unwrap();
        // Counted from when the second piece came (0.2 s), the end passes (1.2 s) before
        // the third comes (1.7 s); counted from when the disk took it (1.4 s), it does not
        // (2.4 s). At least half a second lies between any two of these that count.
        let idle = Duration::from_secs(1);
        let response = open_get(&client, url, false, 1 << 20, idle)
            .await
            .unwrap()
            .unwrap();
        let (pieces, mut received) = tokio::sync::mpsc::channel(1);
        let disk = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1400)).await;
            let mut written = 0;
            while let Some(piece) = received.recv().await {
                if let Piece::Bytes(bytes) = piece {
                    written += bytes.len();
                }
            }
            written
        });
        let streamed = stream_pieces(response, 1 << 20, idle, &pieces).await;
        drop(pieces);
        assert_eq!(streamed, Ok(()), "given up while the disk was slow");
        assert_eq!(disk.await.unwrap(), 3 * 8192);
    }

    /// Empty pieces, and pieces short of [`PROGRESS`] together, leave the end where it
    /// was; enough bytes, in pieces of any size, put it off by the idle time.
    #[test]
    fn only_real_progress_puts_off_giving_a_download_up() {
        let idle = Duration::from_secs(30);
        let mut progress = Progress::new(idle);
        let first = progress.deadline();
        let at = |seconds: u64| first + Duration::from_secs(seconds);
        for n in 0..100 {
            progress.came(0, at(n));
        }
        assert_eq!(progress.deadline(), first);
        for n in 1..PROGRESS {
            progress.came(1, at(n % 29));
        }
        assert_eq!(progress.deadline(), first);
        progress.came(1, at(10));
        assert_eq!(progress.deadline(), at(10) + idle);
        progress.came(PROGRESS as usize, at(20));
        assert_eq!(progress.deadline(), at(20) + idle);
    }

    /// What could not be written (a full disk) is told as such, plain or encrypted, not
    /// as a download that failed; a download that ended early still is one.
    #[test]
    fn a_file_that_could_not_be_written_says_why() {
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        struct Full;
        impl std::io::Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::StorageFull,
                    "the disk is full",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let pieces = |bytes: Vec<u8>, end: bool| {
            let (sender, received) = tokio::sync::mpsc::channel(4);
            sender
                .try_send(Piece::Bytes(matrix_sdk::bytes::Bytes::from(bytes)))
                .unwrap();
            if end {
                sender.try_send(Piece::End).unwrap();
            }
            Pieces::new(received)
        };
        let plain = vec![7u8; 100_000];
        let written = copy_pieces(&mut pieces(plain.clone(), true), None, &mut Full, 1 << 20);
        assert_eq!(written, Err("the disk is full".to_owned()));

        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let info = encryptor.finish();
        let written = copy_pieces(&mut pieces(secret, true), Some(info), &mut Full, 1 << 20);
        assert_eq!(written, Err("the disk is full".to_owned()));

        let mut kept = Vec::new();
        let early = copy_pieces(&mut pieces(plain, false), None, &mut kept, 1 << 20);
        assert_eq!(early, Err("the download failed".to_owned()));
    }

    /// A save that was given up while its writer still worked keeps nothing, where the
    /// writer named the file after the user had been told the save failed.
    #[test]
    fn a_save_given_up_while_it_is_written_keeps_nothing() {
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-given-up-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let (sender, received) = tokio::sync::mpsc::channel(4);
        sender
            .try_send(Piece::Bytes(matrix_sdk::bytes::Bytes::from_static(
                b"hello",
            )))
            .unwrap();
        sender.try_send(Piece::End).unwrap();
        let given_up = std::sync::atomic::AtomicBool::new(true);
        let written = write_pieces(
            Pieces::new(received),
            None,
            &dir,
            "note.txt",
            1000,
            &given_up,
        );
        assert_eq!(written, Err("the download was given up".to_owned()));
        let left = std::fs::read_dir(&dir).map_or(0, Iterator::count);
        assert_eq!(left, 0, "nothing stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder that cannot be written in is told at once, also while the server is slow
    /// to send anything: the download used to wait for its next piece (or for the idle
    /// time) before it noticed the writer had stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_that_cannot_be_written_in_is_told_at_once() {
        let client = serve_on(Arc::default(), Vec::new(), None).await;
        let base = std::env::temp_dir().join(format!(
            "matrix-rat-not-a-folder-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        // A file where a folder should be: no one may make a folder in it, not even root.
        std::fs::write(&base, b"").unwrap();
        let source = MediaSource::Plain(<&MxcUri>::from("mxc://example.org/stall").to_owned());
        let began = crate::time::Instant::now();
        let saved = save_to_dir(
            &client,
            &source,
            base.join("downloads"),
            "stall.bin".to_owned(),
            1_000_000,
            Duration::from_secs(10),
        )
        .await;
        let took = began.elapsed();
        let _ = std::fs::remove_file(&base);
        let why = saved.unwrap_err();
        assert_ne!(why, "the download failed");
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    /// A file saved into a folder comes piece by piece and is written as it comes:
    /// one that goes on and on stops at the cap, one that stalls is given up when idle,
    /// an encrypted one is decrypted on the way and kept only if its hash holds, and none
    /// of those that failed leaves anything in the folder. Before, the SDK read the whole
    /// file into memory, without a cap, and a stall held the save for 30 minutes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_saved_into_a_folder_is_capped_checked_and_given_up_when_it_stalls() {
        use std::sync::atomic::{AtomicU64, Ordering};

        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        // Larger than one piece of the body.
        let plain: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        let sent = Arc::new(AtomicU64::new(0));
        let client = serve_with(sent.clone(), secret).await;
        let plain_file = |name: &str| MediaSource::Plain(<&MxcUri>::from(name).to_owned());
        let encrypted = |name: &str| {
            let uri = <&MxcUri>::from(name).to_owned();
            let file = EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
            MediaSource::Encrypted(Box::new(file))
        };
        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-save-dir-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let idle = Duration::from_millis(400);
        let save = |source: MediaSource, name: &str, limit: u64| {
            let client = client.clone();
            let dir = dir.clone();
            let name = name.to_owned();
            async move { save_to_dir(&client, &source, dir, name, limit, idle).await }
        };

        let small = save(plain_file("mxc://example.org/small"), "note.txt", 1000).await;
        assert_eq!(small, Ok(dir.join("note.txt")));
        assert_eq!(std::fs::read(dir.join("note.txt")).unwrap(), b"hello");

        let secret = save(encrypted("mxc://example.org/secret"), "data.bin", 1_000_000).await;
        assert_eq!(secret, Ok(dir.join("data.bin")));
        assert_eq!(std::fs::read(dir.join("data.bin")).unwrap(), plain);

        let tampered = save(
            encrypted("mxc://example.org/tampered"),
            "bad.bin",
            1_000_000,
        )
        .await;
        assert_eq!(tampered, Err("the download failed".to_owned()));

        // Goes on for 256 MB if allowed to.
        let endless = save(
            plain_file("mxc://example.org/endless"),
            "big.bin",
            1_000_000,
        )
        .await;
        let endless = endless.unwrap_err();
        assert!(endless.starts_with("big.bin is too large"), "{endless}");
        assert!(sent.load(Ordering::SeqCst) < 64 * 1024 * 1024);

        // Says it is 1 GB: refused before the body.
        let declared = save(
            plain_file("mxc://example.org/declared"),
            "huge.bin",
            1_000_000,
        )
        .await;
        let declared = declared.unwrap_err();
        assert!(
            declared.starts_with("huge.bin is too large: 1"),
            "{declared}"
        );

        let began = crate::time::Instant::now();
        let stalled = save(
            plain_file("mxc://example.org/stall"),
            "stall.bin",
            1_000_000,
        )
        .await;
        assert_eq!(stalled, Err("the download failed".to_owned()));
        assert!(began.elapsed() < Duration::from_millis(1500));

        // Nothing of those that failed stays, not even a hidden partial file.
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["data.bin", "note.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The agent channel's fetch: what comes is decrypted and has to be what the message
    /// said, and what does not end is not read to its end, whatever size it was said to
    /// have. The SDK's cache is not filled, and not asked: it could hold another file
    /// under the same address.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_for_an_agent_is_capped_checked_and_never_from_the_cache() {
        use std::sync::atomic::{AtomicU64, Ordering};

        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let plain = b"a file of the user's".to_vec();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        let sent = Arc::new(AtomicU64::new(0));
        let client = serve_with(sent.clone(), secret).await;
        let file = |name: &str| {
            let uri = <&MxcUri>::from(name).to_owned();
            EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone())
        };
        let limit = crate::agent::proto::MAX_FILE as u64;
        let fetch = async |name: &str| fetch_encrypted(&client, &file(name), limit).await;

        assert_eq!(fetch("mxc://example.org/secret").await, Ok(plain));
        let cached = MediaRequestParameters {
            source: MediaSource::Encrypted(Box::new(file("mxc://example.org/secret"))),
            format: MediaFormat::File,
        };
        let store = client.media_store().lock().await.unwrap();
        let cached = store.get_media_content(&cached).await.unwrap();
        drop(store);
        assert!(cached.is_none());
        assert_eq!(
            fetch("mxc://example.org/tampered").await,
            Err(Refused::Failed)
        );
        assert!(matches!(
            fetch("mxc://example.org/declared").await,
            Err(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })
        ));
        // Goes on for 256 MB if allowed to.
        assert!(matches!(
            fetch("mxc://example.org/endless").await,
            Err(Refused::TooLarge(_) | Refused::LargerThanDeclared { .. })
        ));
        assert!(sent.load(Ordering::SeqCst) < 64 * 1024 * 1024);
    }

    /// Fault proxy, media: through a proxy in front of a real homeserver that drips,
    /// cuts or stalls a file's answer, a slow download goes on past the client's timeout,
    /// a cut one fails, and a stalled one ends when idle.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_media_that_drips_is_cut_or_stalls() {
        use crate::matrix::chaos::{Fault, Proxy, Rule};

        async fn log_in(url: &str, config: Option<matrix_sdk::config::RequestConfig>) -> Client {
            let user = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
            let password =
                std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
            let mut builder = Client::builder().homeserver_url(url);
            if let Some(config) = config {
                builder = builder.request_config(config);
            }
            let client = builder.build().await.unwrap();
            client
                .matrix_auth()
                .login_username(&user, &password)
                .initial_device_display_name("matrix-rat chaos media test")
                .send()
                .await
                .unwrap();
            client
        }

        const LIMIT: u64 = 1024 * 1024;
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let direct = log_in(&homeserver, None).await;
        let data: Vec<u8> = (0..256 * 1024u32).map(|n| (n % 251) as u8).collect();
        let uri = direct
            .media()
            .upload(&mime::APPLICATION_OCTET_STREAM, data.clone(), None)
            .await
            .unwrap()
            .content_uri;
        let proxy = Proxy::start(&homeserver).await;
        let config = matrix_sdk::config::RequestConfig::new().timeout(Duration::from_secs(2));
        let client = log_in(&proxy.url, Some(config)).await;
        let url = || media_url(&client, &uri, None, true).unwrap();

        // 256 KiB at 64 KiB a second: four seconds, twice the client's timeout.
        proxy.add(
            Rule::on(
                "/download/",
                Fault::Drip {
                    bytes_per_s: 64 * 1024,
                },
            )
            .times(1),
        );
        let began = crate::time::Instant::now();
        let slow =
            bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
        assert_eq!(slow, Ok(Some(data.clone())));
        assert!(began.elapsed() > Duration::from_secs(2));

        proxy.clear();
        proxy.add(Rule::on("/download/", Fault::Truncate { at: 1000 }).times(1));
        let cut = bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
        assert_eq!(cut, Err(Refused::Failed));

        proxy.clear();
        proxy.add(Rule::on("/download/", Fault::Stall { after_head: true }).times(1));
        let began = crate::time::Instant::now();
        let stalled =
            bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(1)).await;
        assert_eq!(stalled, Err(Refused::Failed));
        assert!(began.elapsed() < Duration::from_secs(5));

        // And untouched, all of it.
        proxy.clear();
        let whole =
            bounded_get_idle(&client, url(), true, LIMIT, None, Duration::from_secs(3)).await;
        assert_eq!(whole, Ok(Some(data)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn downloads_stop_at_the_byte_limit() {
        use std::sync::atomic::{AtomicU64, Ordering};
        const LIMIT: u64 = 1024 * 1024;
        let sent = Arc::new(AtomicU64::new(0));
        let client = serve(sent.clone()).await;
        let url = |name: &str| client.homeserver().join(name).unwrap();

        let small = bounded_get(&client, url("small"), false, LIMIT, None).await;
        assert_eq!(small, Ok(Some(b"hello".to_vec())));
        // Exactly at the limit is fine, one byte less of a limit is not.
        assert!(
            bounded_get(&client, url("small"), false, 5, None)
                .await
                .is_ok()
        );
        let tight = bounded_get(&client, url("small"), false, 4, None).await;
        assert_eq!(tight, Err(Refused::TooLarge(Some(5))));

        // A stated size above the limit is refused before the body.
        let declared = bounded_get(&client, url("declared"), false, LIMIT, None).await;
        assert_eq!(declared, Err(Refused::TooLarge(Some(999_999_999))));

        // No stated size: given up as soon as the limit is passed. The server was
        // ready to send 256 MB; it got rid of little more than the limit plus what
        // fits into the buffers of the connection.
        let endless = bounded_get(&client, url("endless"), false, LIMIT, None).await;
        assert_eq!(endless, Err(Refused::TooLarge(None)));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = sent.load(Ordering::SeqCst);
        assert!((LIMIT..32 * LIMIT).contains(&sent), "{sent}");

        // An address the server does not know: try the older one, or give up.
        assert_eq!(
            bounded_get(&client, url("x"), true, LIMIT, None).await,
            Ok(None)
        );
        let missing = bounded_get(&client, url("x"), false, LIMIT, None).await;
        assert_eq!(missing, Err(Refused::Failed));
        // Not logged in, so there is no token to send.
        let denied = bounded_get(&client, url("token"), true, LIMIT, None).await;
        assert_eq!(denied, Err(Refused::Failed));

        assert_eq!(
            Refused::TooLarge(Some(34_000_000)).reason(),
            "too large to show (34 MB)"
        );
        assert_eq!(
            Refused::TooLarge(None).reason(),
            "too large to show (over 20 MB)"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn files_are_fetched_decrypted_checked_and_cached() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let plain: Vec<u8> = (0..5000u32).map(|n| (n % 251) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        assert_ne!(secret, plain);
        let client = serve_with(Arc::default(), secret).await;
        let encrypted = |name: &str| {
            let uri = <&MxcUri>::from(name).to_owned();
            let file = EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
            MediaSource::Encrypted(Box::new(file))
        };

        // Decrypted on the way; over the limit it is refused all the same.
        let source = encrypted("mxc://example.org/secret");
        assert_eq!(
            get(&client, &source, None, 100).await,
            Err(Refused::TooLarge(Some(5000)))
        );
        assert_eq!(get(&client, &source, None, 10_000).await, Ok(plain.clone()));
        // A file that does not match its hash is not shown, and not kept.
        let bad = encrypted("mxc://example.org/tampered");
        assert_eq!(get(&client, &bad, None, 10_000).await, Err(Refused::Failed));
        let kept = |source: &MediaSource| {
            let request = MediaRequestParameters {
                source: source.clone(),
                format: MediaFormat::File,
            };
            let client = client.clone();
            async move {
                let store = client.media_store().lock().await.unwrap();
                store.get_media_content(&request).await.unwrap()
            }
        };
        // Remote encrypted sources are decrypted and verified on every fetch rather than
        // cached in the URI-keyed media store.
        assert_eq!(kept(&source).await, None);
        assert_eq!(kept(&bad).await, None);

        // Unencrypted: the file and its thumbnail, each under its own cache entry;
        // what was refused for its size never reaches the cache.
        let small = MediaSource::Plain(mxc_uri!("mxc://example.org/small").to_owned());
        assert_eq!(
            get(&client, &small, Some(Thumb::scale((640, 480))), 100).await,
            Ok(b"hello".to_vec())
        );
        assert_eq!(kept(&small).await, None);
        assert_eq!(get(&client, &small, None, 100).await, Ok(b"hello".to_vec()));
        assert_eq!(kept(&small).await, Some(b"hello".to_vec()));
        let endless = MediaSource::Plain(mxc_uri!("mxc://example.org/endless").to_owned());
        assert_eq!(
            get(&client, &endless, None, 100_000).await,
            Err(Refused::TooLarge(None))
        );
        assert_eq!(kept(&endless).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn get_with_cache_false_skips_store_and_reads_existing_entry() {
        use matrix_sdk::ruma::mxc_uri;

        let client = serve(Arc::default()).await;
        let small = MediaSource::Plain(mxc_uri!("mxc://example.org/small").to_owned());
        let request = MediaRequestParameters {
            source: small.clone(),
            format: MediaFormat::File,
        };

        // Fetching with `cache = false` returns the payload without populating media_store.
        assert_eq!(
            get_with_cache(&client, &small, None, 100, false).await,
            Ok(b"hello".to_vec())
        );
        {
            let store = client.media_store().lock().await.unwrap();
            assert_eq!(store.get_media_content(&request).await.unwrap(), None);
        }

        // Pre-populated store entries (e.g. send-queue local echoes) are still read first.
        let cached = MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/echo").to_owned());
        let cached_req = MediaRequestParameters {
            source: cached.clone(),
            format: MediaFormat::File,
        };
        {
            let store = client.media_store().lock().await.unwrap();
            store
                .add_media_content(
                    &cached_req,
                    b"local-video".to_vec(),
                    IgnoreMediaRetentionPolicy::No,
                )
                .await
                .unwrap();
        }
        assert_eq!(
            get_with_cache(&client, &cached, None, 100, false).await,
            Ok(b"local-video".to_vec())
        );
        assert_eq!(
            get_with_cache(&client, &cached, None, 4, false).await,
            Err(Refused::TooLarge(Some(11)))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn decrypt_media_handles_empty_multichunk_and_tampered() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypt = |plain: &[u8]| {
            let mut input = std::io::Cursor::new(plain);
            let mut encryptor = AttachmentEncryptor::new(&mut input);
            let mut ciphertext = Vec::new();
            encryptor.read_to_end(&mut ciphertext).unwrap();
            let keys = encryptor.finish();
            let file = EncryptedFile::new(
                mxc_uri!("mxc://example.org/blob").to_owned(),
                keys.encryption_info,
                keys.hashes,
            );
            (ciphertext, file)
        };

        for len in [
            0usize,
            1,
            15,
            16,
            17,
            DECRYPT_CHUNK - 1,
            DECRYPT_CHUNK,
            DECRYPT_CHUNK + 123,
            DECRYPT_CHUNK * 2 + 37,
        ] {
            let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let (ciphertext, file) = encrypt(&plain);
            let in_place = ciphertext.clone();
            let orig_ptr = in_place.as_ptr();
            let decrypted = decrypt_media(in_place, MediaEncryptionInfo::from(file.clone()))
                .await
                .unwrap_or_else(|err| panic!("round-trip failed for len={len}: {err:?}"));
            assert_eq!(decrypted, plain, "round-trip mismatch for len={len}");
            if len > 0 {
                // Zero-copy in-place decryption reuses the exact ciphertext allocation.
                assert_eq!(
                    decrypted.as_ptr(),
                    orig_ptr,
                    "decrypt_media reallocated instead of decrypting in place for len={len}"
                );
            }
            if !ciphertext.is_empty() {
                for idx in [0, ciphertext.len() / 2, ciphertext.len() - 1] {
                    let mut tampered = ciphertext.clone();
                    tampered[idx] ^= 0x01;
                    assert_eq!(
                        decrypt_media(tampered, MediaEncryptionInfo::from(file.clone())).await,
                        Err(Refused::Failed),
                        "tampered ciphertext accepted for len={len} at idx={idx}"
                    );
                }
            }
        }
    }

    #[test]
    fn decrypt_to_writer_streams_enforces_limit_and_verifies_hash() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypt = |plain: &[u8]| {
            let mut input = std::io::Cursor::new(plain);
            let mut encryptor = AttachmentEncryptor::new(&mut input);
            let mut ciphertext = Vec::new();
            encryptor.read_to_end(&mut ciphertext).unwrap();
            let keys = encryptor.finish();
            let file = EncryptedFile::new(
                mxc_uri!("mxc://example.org/stream").to_owned(),
                keys.encryption_info,
                keys.hashes,
            );
            (ciphertext, file)
        };

        // Empty and multi-64KiB-chunk payloads stream cleanly.
        for len in [0usize, 17, 64 * 1024, 64 * 1024 * 2 + 99] {
            let plain: Vec<u8> = (0..len).map(|i| ((i * 7) % 251) as u8).collect();
            let (ciphertext, file) = encrypt(&plain);
            let mut out = Vec::new();
            let written = decrypt_to_writer(
                &mut std::io::Cursor::new(&ciphertext),
                &mut out,
                MediaEncryptionInfo::from(file.clone()),
                len as u64,
            )
            .unwrap();
            assert_eq!(written, len as u64);
            assert_eq!(out, plain);

            if len > 0 {
                // One byte over max_bytes is refused immediately.
                let mut truncated = Vec::new();
                assert_eq!(
                    decrypt_to_writer(
                        &mut std::io::Cursor::new(&ciphertext),
                        &mut truncated,
                        MediaEncryptionInfo::from(file.clone()),
                        (len - 1) as u64,
                    ),
                    Err(Refused::TooLarge(None))
                );
                // Tampered payload fails SHA-256 verification at EOF.
                let mut bad = ciphertext;
                bad[len / 2] ^= 0x80;
                let mut sink = Vec::new();
                assert_eq!(
                    decrypt_to_writer(
                        &mut std::io::Cursor::new(&bad),
                        &mut sink,
                        MediaEncryptionInfo::from(file),
                        len as u64,
                    ),
                    Err(Refused::Failed)
                );
            }
        }
    }

    #[test]
    fn grow_bounded_caps_capacity_at_limit_and_refuses_overflow() {
        const LIMIT: u64 = 1_000_000;
        let mut buf = Vec::new();
        let chunk = [0xABu8; 64 * 1024];
        while (buf.len() as u64) + (chunk.len() as u64) <= LIMIT {
            grow_bounded(&mut buf, chunk.len(), LIMIT).unwrap();
            buf.extend_from_slice(&chunk);
            assert!(
                buf.capacity() as u64 <= LIMIT,
                "capacity {} exceeded limit {LIMIT}",
                buf.capacity()
            );
        }
        let remaining = (LIMIT as usize) - buf.len();
        grow_bounded(&mut buf, remaining, LIMIT).unwrap();
        buf.extend_from_slice(&chunk[..remaining]);
        assert_eq!(buf.len() as u64, LIMIT);
        assert_eq!(buf.capacity() as u64, LIMIT);

        // One more byte refuses cleanly without reallocating.
        assert_eq!(
            grow_bounded(&mut buf, 1, LIMIT),
            Err(Refused::TooLarge(None))
        );
        assert_eq!(buf.capacity() as u64, LIMIT);
    }

    #[test]
    fn grow_bounded_steps_linearly_past_threshold_for_large_no_content_length_streams() {
        const LIMIT: u64 = 100_000_000;
        let mut buf = Vec::new();
        let chunk_len = 64 * 1024;
        let mut prev_cap = 0usize;
        let mut total = 0usize;
        while (total + chunk_len) as u64 <= LIMIT {
            grow_bounded(&mut buf, chunk_len, LIMIT).unwrap();
            let cap = buf.capacity();
            if cap != prev_cap {
                assert!(cap as u64 <= LIMIT);
                if prev_cap >= LINEAR_GROW_THRESHOLD {
                    // Past 16 MiB, capacity steps by at most LINEAR_GROW_STEP (8 MiB),
                    // never doubling (e.g. 64 MiB -> 96/128 MiB).
                    assert!(
                        cap - prev_cap <= LINEAR_GROW_STEP,
                        "step from {prev_cap} to {cap} exceeded LINEAR_GROW_STEP ({LINEAR_GROW_STEP})"
                    );
                }
                prev_cap = cap;
            }
            // Advance len without touching memory in a fast loop by pushing zeroed chunks.
            buf.resize(total + chunk_len, 0);
            total += chunk_len;
        }
        assert!(buf.capacity() as u64 <= LIMIT);
    }

    #[test]
    fn budget_reservation_uses_declared_size_with_slack_and_cap_fallback() {
        let mib = ByteBudget::MIB;
        // 15 KiB voice note reserves declared + 1 MiB slack (2 MiB permits) identically as
        // both reservation and transfer ceiling.
        assert_eq!(
            budget_reservation(Some(15_000), audio::MAX_FILE),
            (15_000 + mib, 15_000 + mib)
        );
        // Exact MiB multiple gets a full 1 MiB of slack (downloads N3).
        assert_eq!(
            budget_reservation(Some(mib), audio::MAX_FILE),
            (2 * mib, 2 * mib)
        );
        // 16 MiB file gets declared / 8 = 2 MiB of slack.
        assert_eq!(
            budget_reservation(Some(16 * mib), audio::MAX_FILE),
            (18 * mib, 18 * mib)
        );
        // Declared larger than cap clamps to cap.
        assert_eq!(
            budget_reservation(Some(200_000_000), MAX_DOWNLOAD),
            (MAX_DOWNLOAD, MAX_DOWNLOAD)
        );
        // Unknown size falls back to cap.
        assert_eq!(
            budget_reservation(None, MAX_DOWNLOAD),
            (MAX_DOWNLOAD, MAX_DOWNLOAD)
        );
        assert_eq!(
            budget_reservation(None, audio::MAX_FILE),
            (audio::MAX_FILE, audio::MAX_FILE)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn small_voice_note_acquires_budget_alongside_four_max_size_pictures() {
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let mut photos = Vec::new();
        for _ in 0..4 {
            photos.push(budget.acquire(MAX_DOWNLOAD).await.unwrap());
        }
        // 80 MiB held by 4 max-size pictures; a 15 KiB voice note reserves only 2 MiB (+1 MiB
        // cache copy = 3 MiB), well below audio::MAX_FILE (96 MiB).
        let (voice_reserve, voice_limit) = budget_reservation(Some(15_000), audio::MAX_FILE);
        let voice_reserve = voice_reserve + cache_copy_allowance(true, voice_limit);
        assert_eq!(budget.permits_for(voice_reserve), 3);
        let voice = tokio::time::timeout(Duration::from_secs(1), budget.acquire(voice_reserve))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(budget.available_permits(), 128 - 80 - 3);
        drop(voice);
        drop(photos);
        assert_eq!(budget.available_permits(), 128);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn media_fetch_save_audio_video_and_forward_share_single_byte_budget() {
        use matrix_sdk::ruma::mxc_uri;

        let png = tiny_png_bytes();
        let client = serve_with(Arc::default(), png.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

        // Exhaust the shared budget to simulate a 200 MB desktop video in flight.
        let exclusive = budget.acquire(250_000_000).await.unwrap();
        assert_eq!(budget.available_permits(), 0);

        let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
        let att = |key: &str| Attachment {
            key: key.to_owned(),
            name: "sample.png".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(src.clone()),
            size: Some(png.len() as u64),
            mime: Some("image/png".to_owned()),
            audio: None,
            gif_loop: false,
        };

        // 1. Launch fetch (picture), save (browser download), fetch_audio (in-memory),
        //    fetch_video, and download_for_forward while the budget is exhausted.
        media.fetch(
            "pic-1".to_owned(),
            MediaRef {
                full: src.clone(),
                thumbnail: None,
            },
            Some(png.len() as u64),
            true,
            None,
        );
        media.save(
            att("save-1"),
            SaveTo::Download,
            false,
            Some(files::LARGE_FILE),
        );
        media.fetch_audio(1, att("audio-1"), None);
        media.fetch_video(2, att("video-1"), files::LARGE_FILE);
        let fwd_client = client.clone();
        let fwd_src = src.clone();
        let fwd_budget = media.budget_handle();
        let png_len = png.len() as u64;
        let fwd_task = tokio::spawn(async move {
            download_for_forward(
                &fwd_client,
                &fwd_src,
                Some(png_len),
                Some(files::BIG_FILE),
                Duration::from_secs(5),
                IDLE,
                fwd_budget.as_ref(),
            )
            .await
        });

        // None of the 5 transfers may complete while the budget is held (proving every
        // path acquires the shared budget).
        assert!(
            tokio::time::timeout(Duration::from_millis(80), rx.recv())
                .await
                .is_err(),
            "a media transfer bypassed the shared ByteBudget"
        );
        assert!(
            !fwd_task.is_finished(),
            "forward bypassed the shared ByteBudget"
        );

        // Release the budget: every queued transfer must now succeed cleanly.
        drop(exclusive);

        let mut saw_pic = false;
        let mut saw_save = false;
        let mut saw_audio = false;
        let mut saw_video = false;
        for _ in 0..4 {
            let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                MatrixEvent::Image { key, result, .. } if key == "pic-1" => {
                    assert!(result.is_ok(), "queued picture failed: {:?}", result.err());
                    saw_pic = true;
                }
                MatrixEvent::FileSaved { key, result, .. } if key == "save-1" => {
                    assert!(result.is_ok(), "queued save failed: {result:?}");
                    saw_save = true;
                }
                MatrixEvent::AudioFetched { id: 1, result } => {
                    assert!(result.is_ok(), "queued audio failed: {result:?}");
                    saw_audio = true;
                }
                MatrixEvent::VideoFetched { id: 2, result } => {
                    assert!(result.is_ok(), "queued video failed: {result:?}");
                    saw_video = true;
                }
                other => panic!("unexpected event: {}", other.describe()),
            }
        }
        assert!(saw_pic && saw_save && saw_audio && saw_video);
        assert_eq!(fwd_task.await.unwrap().unwrap(), png);
        assert_eq!(budget.available_permits(), 128);
    }

    /// Discriminates `M-2`: holds 124 of 128 permits (leaving only 4 MiB free) and proves
    /// every transfer path (`fetch_audio`, `fetch_video`, `save`, `download_for_forward`,
    /// native `fetch`, and browser `download_for_budgeted`) actually reserves its small
    /// declared reservation (2-3 MiB <= 4 MiB) rather than its full cap (20-96 MiB, which
    /// would block and fail).
    #[tokio::test(flavor = "multi_thread")]
    async fn all_download_paths_reserve_declared_size_not_full_cap() {
        use matrix_sdk::ruma::mxc_uri;

        let png = tiny_png_bytes();
        let client = serve_with(Arc::default(), png.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

        // Hold 124 of 128 permits, leaving only 4 MiB available.
        let _held = budget.acquire(124 * ByteBudget::MIB).await.unwrap();
        assert_eq!(budget.available_permits(), 4);

        let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
        let att = |key: &str| Attachment {
            key: key.to_owned(),
            name: "voice.ogg".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(src.clone()),
            size: Some(15_000),
            mime: Some("audio/ogg".to_owned()),
            audio: None,
            gif_loop: false,
        };

        // 1. fetch_audio (would need 96 MiB if reserving audio::MAX_FILE).
        media.fetch_audio(1, att("a1"), None);
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("fetch_audio blocked — reserved cap instead of declared size")
            .unwrap();
        assert!(matches!(
            ev,
            MatrixEvent::AudioFetched {
                id: 1,
                result: Ok(_)
            }
        ));

        // 2. fetch_video (would need 96 MiB if reserving LARGE_FILE).
        media.fetch_video(2, att("v1"), files::LARGE_FILE);
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("fetch_video blocked — reserved cap instead of declared size")
            .unwrap();
        assert!(matches!(
            ev,
            MatrixEvent::VideoFetched {
                id: 2,
                result: Ok(_)
            }
        ));

        // 3. save (would need 96 MiB if reserving LARGE_FILE).
        media.save(att("s1"), SaveTo::Download, false, Some(files::LARGE_FILE));
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("save blocked — reserved cap instead of declared size")
            .unwrap();
        assert!(matches!(ev, MatrixEvent::FileSaved { result: Ok(_), .. }));

        // 4. download_for_forward (would need 20 MiB if reserving BIG_FILE).
        let fwd = tokio::time::timeout(
            Duration::from_secs(2),
            download_for_forward(
                &client,
                &src,
                Some(15_000),
                Some(files::BIG_FILE),
                Duration::from_secs(5),
                IDLE,
                media.budget_handle().as_ref(),
            ),
        )
        .await
        .expect("download_for_forward blocked — reserved cap instead of declared size")
        .unwrap();
        assert_eq!(fwd, png);

        // 5. picture full fetch (would need 20 MiB if reserving MAX_DOWNLOAD).
        media.fetch(
            "pic-full".to_owned(),
            MediaRef {
                full: src.clone(),
                thumbnail: None,
            },
            Some(15_000),
            true,
            None,
        );
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("picture full fetch blocked — reserved cap instead of declared size")
            .unwrap();
        assert!(matches!(ev, MatrixEvent::Image { result: Ok(_), .. }));

        // 6. browser picture full fetch with explicit budget (N5: server thumb reserves 3 MiB <= 4 MiB).
        let mut deadline = TimeoutBudget::new(TIMEOUT);
        let got = tokio::time::timeout(
            Duration::from_secs(2),
            download_for_budgeted(
                &client,
                &MediaRef {
                    full: src,
                    thumbnail: None,
                },
                Some(15_000),
                true,
                true,
                None,
                Some(&budget),
                &mut deadline,
            ),
        )
        .await
        .expect("browser picture full fetch blocked")
        .unwrap();
        assert_eq!(got.bytes, png);
        assert!(!got.from_full);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn declared_oversize_and_under_declared_transfers_are_enforced_against_budget() {
        use matrix_sdk::ruma::mxc_uri;

        // Serve a 2 MiB body on /secret.
        let two_mib = vec![0x5Au8; 2 * 1024 * 1024];
        let client = serve_with(Arc::default(), two_mib.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
        let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

        // 1. While the budget is completely held, declared-oversize save/audio/video/forward
        //    reject immediately without waiting on the budget.
        let exclusive = budget.acquire(250_000_000).await.unwrap();
        let huge = |key: &str| Attachment {
            key: key.to_owned(),
            name: "huge.bin".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(src.clone()),
            size: Some(300_000_000),
            mime: None,
            audio: None,
            gif_loop: false,
        };
        media.save(
            huge("s-big"),
            SaveTo::Download,
            false,
            Some(files::LARGE_FILE),
        );
        media.fetch_audio(10, huge("a-big"), None);
        media.fetch_video(11, huge("v-big"), files::LARGE_FILE);
        assert!(matches!(
            download_for_forward(
                &client,
                &src,
                Some(files::BIG_FILE + 1),
                Some(files::BIG_FILE),
                Duration::from_secs(5),
                IDLE,
                media.budget_handle().as_ref(),
            )
            .await,
            Err(Refused::TooLarge(Some(_)))
        ));
        for _ in 0..3 {
            let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                MatrixEvent::FileSaved { result: Err(_), .. }
                | MatrixEvent::AudioFetched { result: Err(_), .. }
                | MatrixEvent::VideoFetched {
                    result: Err(crate::video::FetchError::TooLarge),
                    ..
                } => {}
                other => panic!(
                    "expected immediate oversize rejection, got {}",
                    other.describe()
                ),
            }
        }
        drop(exclusive);

        // 2. Exact MiB declared size (1 MiB declared, 2 MiB actual) fits within the 1 MiB
        //    slack (`downloads N3`) and succeeds.
        let exact_mib_plus_slack = download_for_forward(
            &client,
            &src,
            Some(ByteBudget::MIB),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        )
        .await
        .expect("1 MiB declared + 1 MiB slack must accept a 2 MiB body");
        assert_eq!(exact_mib_plus_slack.len(), two_mib.len());

        // 3. Under-declared transfer (sender claims 15 KiB -> effective limit 15 KiB + 1 MiB,
        //    but server actually sends 2 MiB) fails with an honest "larger than its sender
        //    declared" reason — never lying "up to 100 MB" / "over 100 MB" / "up to 20 MB"
        //    (`downloads N3`).
        let liar = |key: &str| Attachment {
            key: key.to_owned(),
            name: "liar.ogg".to_owned(),
            kind: crate::model::MediaKind::File,
            source: Box::new(src.clone()),
            size: Some(15_000),
            mime: Some("audio/ogg".to_owned()),
            audio: None,
            gif_loop: false,
        };
        media.save(
            liar("s-liar"),
            SaveTo::Download,
            false,
            Some(files::LARGE_FILE),
        );
        media.fetch_audio(20, liar("a-liar"), None);
        media.fetch_video(21, liar("v-liar"), files::LARGE_FILE);
        let fwd_err = download_for_forward(
            &client,
            &src,
            Some(15_000),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            fwd_err,
            Refused::LargerThanDeclared {
                actual: Some(two_mib.len() as u64),
                declared: 15_000,
            }
        );
        let pic_err = {
            let mut deadline = TimeoutBudget::new(TIMEOUT);
            // `browser = false, full = true` skips server thumbnailing and exercises the
            // full-picture download step with the shared browser ByteBudget attached.
            download_for_budgeted(
                &client,
                &MediaRef {
                    full: src.clone(),
                    thumbnail: None,
                },
                Some(15_000),
                true,
                false,
                None,
                Some(&budget),
                &mut deadline,
            )
            .await
            .unwrap_err()
        };
        assert!(
            pic_err.contains("larger than its sender declared") && !pic_err.contains("20 MB"),
            "unexpected picture err: {pic_err}"
        );

        for _ in 0..3 {
            let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                MatrixEvent::FileSaved {
                    result: Err(msg), ..
                } => {
                    assert!(
                        msg.contains("larger than its sender declared")
                            && !msg.contains("up to 100 MB")
                            && !msg.contains("up to 20 MB"),
                        "unexpected save err: {msg}"
                    );
                }
                MatrixEvent::AudioFetched {
                    result: Err(msg), ..
                } => {
                    assert!(
                        msg.contains("larger than its sender declared")
                            && !msg.contains("over 100 MB")
                            && !msg.contains("up to 100 MB"),
                        "unexpected audio err: {msg}"
                    );
                }
                MatrixEvent::VideoFetched {
                    result: Err(crate::video::FetchError::LargerThanDeclared),
                    ..
                } => {}
                other => panic!(
                    "expected under-declared rejection, got {}",
                    other.describe()
                ),
            }
        }
    }

    /// Discriminates `M-1` and `downloads N1` with paused Tokio time:
    /// (a) holding `ByteBudget` for 90 s (`> TIMEOUT = 60 s`) still succeeds once released;
    /// (b) 4 slow picture fallback steps (each taking 22 s -> 502) hit the single 60 s
    ///     deadline rather than taking 88+ s.
    #[tokio::test(start_paused = true)]
    async fn picture_budget_wait_is_outside_deadline_and_multi_step_shares_one_deadline() {
        use matrix_sdk::ruma::mxc_uri;
        use std::sync::atomic::AtomicUsize;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let png = tiny_png_bytes();
        let slow_hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_png = png.clone();
        let server_hits = Arc::clone(&slow_hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let body = server_png.clone();
                let hits = Arc::clone(&server_hits);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut chunk).await {
                            Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    let text = String::from_utf8_lossy(&req);
                    let path = text.split(' ').nth(1).unwrap_or("");
                    if path.contains("/slow") {
                        hits.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(Duration::from_secs(22)).await;
                        let _ = sock
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&body).await;
                    }
                });
            }
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();

        // (a) M-1 + R3-7: Hold the entire ByteBudget for 90 s (> TIMEOUT = 60 s, < BUDGET_WAIT)
        //     and run through `Media::fetch` so an outer `rt::timeout(TIMEOUT, ..)` in `fetch`
        //     would fail this test.
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
        let exclusive = budget.acquire(250_000_000).await.unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(90)).await;
            drop(exclusive);
        });
        let start = tokio::time::Instant::now();
        media.fetch(
            "m1-fast".to_owned(),
            MediaRef {
                full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
                thumbnail: None,
            },
            Some(png.len() as u64),
            true,
            None,
        );
        let event = rx.recv().await.expect("Media::fetch must emit event");
        match event {
            MatrixEvent::Image {
                key,
                full: true,
                result,
            } => {
                assert_eq!(key, "m1-fast");
                assert!(
                    result.is_ok(),
                    "M-1 violated: budget wait tripped timeout: {:?}",
                    result.err()
                );
            }
            other => panic!("unexpected event from Media::fetch: {other:?}"),
        }
        assert!(
            start.elapsed() >= Duration::from_secs(90),
            "expected simulated 90 s budget wait, got {:?}",
            start.elapsed()
        );

        // (b) N1: 4 native fallback steps (small direct -> sender thumb -> server thumb -> full),
        //     each sleeping 22 s before 502, must hit the single 60 s overall deadline during
        //     step 3 (total elapsed ~60 s, <= 3 hits, never reaching step 4 at 88 s).
        let slow_start = tokio::time::Instant::now();
        let slow_media = MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/slow-full").to_owned()),
            thumbnail: Some((
                MediaSource::Plain(mxc_uri!("mxc://example.org/slow-thumb").to_owned()),
                Some(4096),
            )),
        };
        let slow_slot = media.slots.clone().acquire_owned().await.unwrap();
        let err = match load(&client, &slow_media, Some(1024), false, None, slow_slot).await {
            Err(err) => err,
            Ok(_) => panic!("expected multi-step slow load to hit overall deadline"),
        };
        let elapsed = slow_start.elapsed();
        assert_eq!(err, "took too long to load");
        assert!(
            elapsed >= TIMEOUT && elapsed < Duration::from_secs(70),
            "expected single ~60 s overall deadline across steps, took {elapsed:?}"
        );
        assert!(
            slow_hits.load(Ordering::Relaxed) <= 3,
            "step 4 should never start after single 60 s deadline expired (hits={})",
            slow_hits.load(Ordering::Relaxed)
        );

        // (c) R3-1: Holding the entire ByteBudget past BUDGET_WAIT (120 s) must fail the
        //     queued picture with BUSY_DOWNLOAD and free its picture slot instead of holding
        //     the slot for up to SAVE_TIMEOUT (30 min).
        let long_exclusive = budget.acquire(250_000_000).await.unwrap();
        let busy_start = tokio::time::Instant::now();
        media.fetch(
            "r3-1-busy".to_owned(),
            MediaRef {
                full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
                thumbnail: None,
            },
            Some(png.len() as u64),
            true,
            None,
        );
        let busy_event = tokio::time::timeout(BUDGET_WAIT + Duration::from_secs(30), rx.recv())
            .await
            .expect("budget wait was not bounded")
            .expect("Media::fetch must emit busy event after BUDGET_WAIT");
        let busy_elapsed = busy_start.elapsed();
        match busy_event {
            MatrixEvent::Image {
                key,
                full: true,
                result,
            } => {
                assert_eq!(key, "r3-1-busy");
                assert_eq!(result.err().as_deref(), Some(BUSY_DOWNLOAD));
            }
            other => panic!("unexpected busy event: {other:?}"),
        }
        assert!(
            busy_elapsed >= BUDGET_WAIT && busy_elapsed < BUDGET_WAIT + Duration::from_secs(10),
            "expected BUDGET_WAIT ({BUDGET_WAIT:?}) bound, got {busy_elapsed:?}"
        );
        assert_eq!(
            media.slots.available_permits(),
            PARALLEL,
            "picture slot must be freed after BUDGET_WAIT expires"
        );
        drop(long_exclusive);

        // Once the budget is free again, the same picture key can be retried and succeeds.
        media.fetch(
            "r3-1-busy".to_owned(),
            MediaRef {
                full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
                thumbnail: None,
            },
            Some(png.len() as u64),
            true,
            None,
        );
        let retry_event = rx.recv().await.expect("retry fetch must emit event");
        match retry_event {
            MatrixEvent::Image {
                key,
                full: true,
                result,
            } => {
                assert_eq!(key, "r3-1-busy");
                assert!(result.is_ok(), "retry after budget release must succeed");
            }
            other => panic!("unexpected retry event: {other:?}"),
        }
    }

    /// Discriminates `downloads N5` and `R3-8`: every cached thumbnail step reserves at
    /// least `limit + cache_copy_allowance` (reverting server thumbnails to 1 MiB fails).
    #[test]
    fn cached_picture_reservations_include_transfer_and_cache_copy_allowance() {
        let cache_cap = crate::upload::MAX_VIDEO_THUMBNAIL_BYTES as u64;
        assert_eq!(cache_copy_allowance(false, THUMBNAIL_BUDGET), 0);
        assert_eq!(cache_copy_allowance(true, THUMBNAIL_BUDGET), cache_cap);
        assert_eq!(cache_copy_allowance(true, 128_000), 128_000);

        let (server_reserve, server_limit) = server_thumb_limits(true);
        assert_eq!(server_limit, THUMBNAIL_BUDGET);
        assert!(
            server_reserve >= server_limit + cache_copy_allowance(true, server_limit),
            "server thumb reserve {server_reserve} must cover transfer {server_limit} + cache copy"
        );
        assert_eq!(server_thumb_limits(false), (MAX_DOWNLOAD, MAX_DOWNLOAD));

        let (sender_undeclared_res, sender_undeclared_lim) =
            sender_thumb_limits(None, true).expect("undeclared sender thumb allowed");
        assert_eq!(sender_undeclared_lim, THUMBNAIL_BUDGET);
        assert!(
            sender_undeclared_res
                >= sender_undeclared_lim + cache_copy_allowance(true, sender_undeclared_lim)
        );

        let (sender_3m_res, sender_3m_lim) =
            sender_thumb_limits(Some(3 * ByteBudget::MIB), true).expect("3 MiB sender thumb");
        assert!(sender_3m_lim >= 3 * ByteBudget::MIB);
        assert!(sender_3m_res >= sender_3m_lim + cache_copy_allowance(true, sender_3m_lim));
    }

    /// Discriminates `downloads N6`: a 3 MiB browser sender thumbnail with `thumbnail_info.size`
    /// declared downloads directly instead of being capped at 2 MiB and falling back to a
    /// much larger full file.
    #[tokio::test(flavor = "multi_thread")]
    async fn browser_sender_thumbnail_uses_declared_size_up_to_max_download() {
        use matrix_sdk::ruma::mxc_uri;
        use std::sync::atomic::AtomicBool;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let thumb_bytes = vec![0x33u8; 3 * 1024 * 1024];
        let full_hit = Arc::new(AtomicBool::new(false));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_thumb = thumb_bytes.clone();
        let server_full_hit = Arc::clone(&full_hit);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let body = server_thumb.clone();
                let hit = Arc::clone(&server_full_hit);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut chunk).await {
                            Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    let text = String::from_utf8_lossy(&req);
                    let path = text.split(' ').nth(1).unwrap_or("");
                    if path.contains("/thumbnail/") {
                        let _ = sock
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    } else if path.contains("/sender-thumb") {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&body).await;
                    } else {
                        hit.store(true, Ordering::Relaxed);
                        let _ = sock
                            .write_all(b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                });
            }
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        let media = MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/huge-full").to_owned()),
            thumbnail: Some((
                MediaSource::Plain(mxc_uri!("mxc://example.org/sender-thumb").to_owned()),
                Some(thumb_bytes.len() as u64),
            )),
        };
        let mut deadline = TimeoutBudget::new(TIMEOUT);
        let got = download_for_budgeted(
            &client,
            &media,
            Some(15 * 1024 * 1024),
            false,
            true,
            None,
            Some(&budget),
            &mut deadline,
        )
        .await
        .expect("3 MiB declared sender thumbnail must succeed in browser mode");
        assert!(!got.from_full);
        assert_eq!(got.bytes.len(), thumb_bytes.len());
        assert!(
            !full_hit.load(Ordering::Relaxed),
            "must not fall back to 15 MiB full file when 3 MiB sender thumb is declared"
        );
    }

    /// Discriminates `L-2` / `downloads N7`: a chunked HTTP response with NO `Content-Length`
    /// pre-reserves `size_hint` exactly so no doubling/regrowth occurs.
    #[tokio::test(flavor = "multi_thread")]
    async fn chunked_download_without_content_length_prereserves_declared_size_hint() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Non-power-of-two size so doubling from 8 KiB chunks would leave capacity 262_144
        // instead of exact 200_000 if `size_hint` pre-reservation were removed.
        const BODY_LEN: usize = 200_000;
        let payload = vec![0x42u8; BODY_LEN];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = payload.clone();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut req = Vec::new();
            let mut chunk = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut chunk).await {
                    Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            }
            let _ = sock
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            for piece in server_payload.chunks(8 * 1024) {
                let hdr = format!("{:x}\r\n", piece.len());
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(piece).await;
                let _ = sock.write_all(b"\r\n").await;
            }
            let _ = sock.write_all(b"0\r\n\r\n").await;
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{addr}"))
            .build()
            .await
            .unwrap();
        let url = Url::parse(&format!("http://{addr}/chunked")).unwrap();
        let got = bounded_get(
            &client,
            url,
            false,
            files::LARGE_FILE,
            Some(BODY_LEN as u64),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(got.len(), BODY_LEN);
        assert_eq!(
            got.capacity(),
            BODY_LEN,
            "read_body must pre-reserve declared size_hint without regrowth"
        );
    }

    /// Discriminates `downloads N2`: native `download_for_forward` (`max_bytes = None`)
    /// accepts a transfer whose declared size exceeds 100 MB and whose real body exceeds
    /// `BIG_FILE` (20 MB), counting real bytes without applying the browser cap.
    #[tokio::test(flavor = "multi_thread")]
    async fn native_download_for_forward_is_unbounded_and_counts_real_bytes() {
        use matrix_sdk::ruma::mxc_uri;

        let over_big = vec![0x7Eu8; (files::BIG_FILE as usize) + 1024];
        let client = serve_with(Arc::default(), over_big.clone()).await;
        let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

        // Native (max_bytes = None): declared 150 MB (> LARGE_FILE) and actual > BIG_FILE succeeds.
        let got = download_for_forward(
            &client,
            &src,
            Some(150_000_000),
            None,
            Duration::from_secs(10),
            IDLE,
            None,
        )
        .await
        .expect("native cross-boundary forward must remain unbounded");
        assert_eq!(got.len(), over_big.len());

        // Browser (max_bytes = Some(BIG_FILE)): rejects actual > BIG_FILE even when undeclared.
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        assert_eq!(
            download_for_forward(
                &client,
                &src,
                None,
                Some(files::BIG_FILE),
                Duration::from_secs(10),
                IDLE,
                Some(&budget),
            )
            .await,
            Err(Refused::TooLarge(Some(over_big.len() as u64)))
        );
    }

    fn tiny_png_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([10, 20, 30, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn byte_budget_clamps_oversized_requests_and_serializes_large_transfers() {
        let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
        assert_eq!(budget.permits_for(0), 1);
        assert_eq!(budget.permits_for(1), 1);
        assert_eq!(budget.permits_for(1024 * 1024), 1);
        assert_eq!(budget.permits_for(1024 * 1024 + 1), 2);
        // Desktop 250 MB video clamps to 128 MiB so it never deadlocks.
        assert_eq!(budget.permits_for(250_000_000), 128);

        let exclusive = budget.acquire(250_000_000).await.unwrap();
        // While an exclusive transfer holds the budget, a second transfer waits.
        assert!(
            tokio::time::timeout(Duration::from_millis(30), budget.acquire(1024 * 1024))
                .await
                .is_err()
        );
        drop(exclusive);

        // Once released, a 100 MB save (96 MiB) blocks a concurrent 100 MB video/audio,
        // while one inline photo (20 MiB) still fits alongside it (96 + 20 = 116 <= 128 MiB).
        let save_permit = tokio::time::timeout(Duration::from_secs(1), budget.acquire(100_000_000))
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
                .await
                .is_err()
        );
        let photo_alongside =
            tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
                .await
                .unwrap()
                .unwrap();
        drop(photo_alongside);
        drop(save_permit);

        // Four concurrent max-size inline photos (4 × 20 MiB = 80 MiB <= 128 MiB) run
        // in parallel without blocking each other.
        let mut concurrent = Vec::new();
        for _ in 0..4 {
            concurrent.push(
                tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        assert_eq!(concurrent.len(), 4);
        // A 100 MB audio download waits while all 4 max-size photos hold 80 MiB (80 + 96 > 128).
        assert!(
            tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
                .await
                .is_err()
        );
    }

    #[test]
    fn validate_browser_avatar_checks_header_without_decoding_pixels() {
        // Minimal valid 96×96 PNG header (IHDR only, truncated before IDAT — a full pixel
        // decoder would fail, proving only header validation runs for browser avatars).
        let mut hdr = Vec::new();
        hdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        hdr.extend_from_slice(&13u32.to_be_bytes());
        hdr.extend_from_slice(b"IHDR");
        hdr.extend_from_slice(&96u32.to_be_bytes());
        hdr.extend_from_slice(&96u32.to_be_bytes());
        hdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        hdr.extend_from_slice(&[0; 4]);

        let ok = validate_browser_avatar(hdr.clone()).expect("header-only PNG accepted");
        assert_eq!(ok.mime, "image/png");
        assert_eq!(ok.original, (96, 96));
        assert_eq!(ok.bytes, hdr);

        // Non-image junk and decompression-bomb headers (e.g. 7000×7000 PNG = 49 MP,
        // `images H1`) are rejected at the header before any browser decode runs.
        assert!(validate_browser_avatar(b"not an image".to_vec()).is_err());
        let mut bomb = hdr.clone();
        bomb[16..20].copy_from_slice(&7_000u32.to_be_bytes());
        bomb[20..24].copy_from_slice(&7_000u32.to_be_bytes());
        assert!(validate_browser_avatar(bomb).is_err());
        let mut huge = hdr;
        huge[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&20_000u32.to_be_bytes());
        assert!(validate_browser_avatar(huge).is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn native_cacheable_caps_at_media_store_limit() {
        let sdk_default = matrix_sdk_base::media::store::MediaRetentionPolicy::default()
            .max_file_size
            .expect("SDK default media retention policy caps single files");
        assert_eq!(NATIVE_CACHE_MAX_BYTES as u64, sdk_default);
        assert!(cacheable(0));
        assert!(cacheable(NATIVE_CACHE_MAX_BYTES));
        assert!(!cacheable(NATIVE_CACHE_MAX_BYTES + 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sound_is_fetched_into_a_private_file_one_at_a_time() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;
        use std::os::unix::fs::PermissionsExt;

        let plain: Vec<u8> = (0..3000u32).map(|n| (n % 7) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        let client = serve_with(Arc::default(), secret).await;
        let attachment = |name: &str, size: Option<u64>| {
            let source = if name.ends_with("secret") {
                let uri = <&MxcUri>::from(name).to_owned();
                let file =
                    EncryptedFile::new(uri, keys.encryption_info.clone(), keys.hashes.clone());
                MediaSource::Encrypted(Box::new(file))
            } else {
                MediaSource::Plain(<&MxcUri>::from(name).to_owned())
            };
            Attachment {
                key: name.to_owned(),
                name: "../../.bashrc".to_owned(),
                size,
                kind: crate::model::MediaKind::Voice,
                source: Box::new(source),
                audio: Some(Arc::new(crate::model::AudioMeta {
                    mime: Some("audio/ogg".to_owned()),
                    ..Default::default()
                })),
                mime: None,
                gif_loop: false,
            }
        };
        let root = std::env::temp_dir().join(format!("matrix-rat-sound-{}", std::process::id()));
        let dir = root.join("default-audio");

        // Decrypted, in a file of its own: owner-only, named at random, never after
        // the sender's name, and gone when dropped.
        let sound = load_audio(
            &client,
            &attachment("mxc://example.org/secret", None),
            dir.clone(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
        let mode = std::fs::metadata(sound.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(sound.path().parent(), Some(dir.as_path()));
        let name = sound
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("play-") && name.ends_with(".ogg"),
            "{name}"
        );
        let path = sound.path().to_owned();
        drop(sound);
        assert!(!path.exists());
        // Too large, by the sender's word (nothing is asked) or by what arrives.
        let large = attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1));
        let refused = load_audio(&client, &large, dir.clone()).await.unwrap_err();
        assert!(refused.starts_with("too large to play here"), "{refused}");
        let missing = attachment("mxc://example.org/x", None);
        let failed = load_audio(&client, &missing, dir.clone())
            .await
            .unwrap_err();
        assert_eq!(failed, "the download failed");

        // Through the worker's way in: one at a time. A download that is replaced, or
        // given up, is not answered.
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let media = Media::new(client.clone(), events);
        media.fetch_audio(
            1,
            attachment("mxc://example.org/endless", None),
            Some(dir.clone()),
        );
        media.fetch_audio(
            2,
            attachment("mxc://example.org/secret", None),
            Some(dir.clone()),
        );
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::AudioFetched {
                id: 2,
                result: Ok(sound @ Fetched::File(_)),
            } => drop(sound),
            other => panic!("{}", other.describe()),
        }
        // Without a folder (the browser's), the decrypted bytes are the answer, and
        // nothing is written.
        media.fetch_audio(7, attachment("mxc://example.org/secret", None), None);
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::AudioFetched {
                id: 7,
                result: Ok(Fetched::Bytes(bytes)),
            } => assert_eq!(bytes, plain),
            other => panic!("{}", other.describe()),
        }
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "nothing is written for the browser"
        );
        media.fetch_audio(
            8,
            attachment("mxc://example.org/declared", Some(audio::MAX_FILE + 1)),
            None,
        );
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::AudioFetched {
                id: 8,
                result: Err(refused),
            } => assert!(refused.starts_with("too large to play here"), "{refused}"),
            other => panic!("{}", other.describe()),
        }
        media.fetch_audio(
            3,
            attachment("mxc://example.org/endless", None),
            Some(dir.clone()),
        );
        media.cancel_audio();
        let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
        assert!(late.is_err(), "a download given up is not answered");
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "nothing is left"
        );

        // A sound to transcribe is fetched beside the one to play and beside others
        // of its kind; one is given up by its number, and then not answered.
        media.fetch_audio(
            4,
            attachment("mxc://example.org/endless", None),
            Some(dir.clone()),
        );
        media.fetch_speech(
            5,
            attachment("mxc://example.org/endless", None),
            dir.clone(),
        );
        media.fetch_speech(6, attachment("mxc://example.org/secret", None), dir.clone());
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::SpeechFetched {
                id: 6,
                result: Ok(sound),
            } => {
                assert_eq!(std::fs::read(sound.path()).unwrap(), plain);
                assert_eq!(sound.path().parent(), Some(dir.as_path()));
            }
            other => panic!("{}", other.describe()),
        }
        media.cancel_speech(5);
        media.cancel_speech(99);
        media.cancel_audio();
        let late = tokio::time::timeout(Duration::from_millis(500), answers.recv()).await;
        assert!(late.is_err(), "a download given up is not answered");
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "nothing is left"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// The frames of a picture that moves come from its whole file, whatever preview there
    /// is; and there is an answer to every request, as the app counts what is on its way.
    #[tokio::test(flavor = "multi_thread")]
    async fn frames_are_made_from_the_whole_file_and_every_request_is_answered() {
        use crate::images::testing::{kitty, kitty_that_plays};
        use crate::images::{Job, Refused};

        let gif = crate::images::demo::demo_animation(crate::model::DEMO_ANIMATION);
        let client = serve_with(Arc::default(), gif).await;
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, events);
        let file = |url: &str, preview: Option<&str>| MediaRef {
            full: MediaSource::Plain(url.into()),
            thumbnail: preview.map(|url| (MediaSource::Plain(url.into()), None)),
        };
        let plays = Job {
            id: 7,
            size: (24, 8),
            graphics: kitty_that_plays(),
        };
        let cannot = Job {
            graphics: kitty(),
            ..plays
        };
        let whole = "mxc://example.org/secret";
        let mut asked = Vec::new();
        for (key, media_ref, viewer, job, expected) in [
            // The preview would stand still (and is not there).
            (
                "gif",
                file(whole, Some("mxc://example.org/missing")),
                false,
                plays,
                Ok(24),
            ),
            ("viewer", file(whole, None), true, plays, Ok(24)),
            (
                "missing",
                file("mxc://example.org/missing", None),
                false,
                plays,
                Err(Refused::Failed),
            ),
            (
                "no picture",
                file("mxc://example.org/small", None),
                false,
                plays,
                Err(Refused::Failed),
            ),
            (
                "elsewhere",
                file(whole, None),
                false,
                cannot,
                Err(Refused::Failed),
            ),
        ] {
            media.fetch_animation(key.to_owned(), media_ref, None, viewer, job);
            asked.push((key, viewer, job, expected));
        }
        for _ in 0..asked.len() {
            let answer = tokio::time::timeout(Duration::from_secs(30), answers.recv())
                .await
                .unwrap()
                .unwrap();
            let MatrixEvent::Animation {
                key,
                viewer,
                job,
                result,
            } = answer
            else {
                panic!("{}", answer.describe());
            };
            let at = asked.iter().position(|(asked, ..)| *asked == key).unwrap();
            let (_, for_viewer, for_job, expected) = asked.remove(at);
            assert_eq!((viewer, job), (for_viewer, for_job), "{key}");
            let frames = result.map(|animation| animation.frame_count());
            assert_eq!(frames, expected, "{key}");
        }
    }

    /// A panic while a lock of `Media` was held (a decoder's, say) used to make every
    /// later fetch panic on the poisoned lock: no picture, avatar or sound loaded again.
    #[tokio::test(flavor = "multi_thread")]
    async fn fetches_go_on_after_a_panic_poisoned_the_locks() {
        use matrix_sdk::ruma::mxc_uri;

        let client = serve(Arc::default()).await;
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, events);
        crate::locks::poison(&media.busy);
        crate::locks::poison(&media.fetches);
        crate::locks::poison(&media.audio);
        crate::locks::poison(&media.video);
        crate::locks::poison(&media.speech);
        let missing = MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/missing").to_owned()),
            thumbnail: None,
        };
        // Twice: the first fetch must also take its key out of `busy` again, or the
        // second would never be asked.
        for _ in 0..2 {
            media.fetch("pic".to_owned(), missing.clone(), None, true, None);
            let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
                .await
                .unwrap()
                .unwrap();
            match answer {
                MatrixEvent::Image {
                    full: true,
                    result: Err(_),
                    ..
                } => {}
                other => panic!("{}", other.describe()),
            }
        }
        media.cancel_audio();
        media.cancel_video();
        media.cancel_speech(1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_deduplicates_in_flight_picture_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use matrix_sdk::ruma::mxc_uri;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut png = Vec::new();
        images::demo_picture(4, 4)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let png = Arc::new(png);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);

        let server_requests = requests.clone();
        let server_png = png.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let requests = server_requests.clone();
                let started_tx = started_tx.clone();
                let mut release = release_rx.clone();
                let png = server_png.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    requests.fetch_add(1, Ordering::SeqCst);
                    let _ = started_tx.send(());
                    let _ = release.wait_for(|&open| open).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        png.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&png).await;
                });
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, events);
        let pic = MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/pic").to_owned()),
            thumbnail: None,
        };

        // First fetch for (key, full=true) reaches the server and pauses on the gate.
        media.fetch("pic".to_owned(), pic.clone(), None, true, None);
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();

        // A second fetch of the same (key, full=true) while in flight is dropped by `busy`.
        media.fetch("pic".to_owned(), pic.clone(), None, true, None);

        // The same key with `full=false` is tracked separately and starts its own request,
        // while a repeat of (key, full=false) while in flight is also dropped.
        media.fetch("pic".to_owned(), pic.clone(), None, false, None);
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        media.fetch("pic".to_owned(), pic.clone(), None, false, None);

        // Release both in-flight responses: one answer per (key, full), two HTTP requests total.
        let _ = release_tx.send(true);
        let mut got = Vec::new();
        for _ in 0..2 {
            let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
                .await
                .unwrap()
                .unwrap();
            match event {
                MatrixEvent::Image {
                    key,
                    full,
                    result: Ok(_),
                } => got.push((key, full)),
                other => panic!("{}", other.describe()),
            }
        }
        got.sort();
        assert_eq!(
            got,
            vec![("pic".to_owned(), false), ("pic".to_owned(), true)]
        );
        let extra = tokio::time::timeout(Duration::from_millis(200), answers.recv()).await;
        assert!(
            extra.is_err(),
            "duplicate in-flight fetch sent a second answer"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        // Once finished, `busy` clears so a later fetch of the same picture answers again.
        media.fetch("pic".to_owned(), pic, None, true, None);
        let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            MatrixEvent::Image {
                key,
                full: true,
                result: Ok(_),
            } => assert_eq!(key, "pic"),
            other => panic!("{}", other.describe()),
        }
    }

    #[tokio::test]
    async fn media_addresses() {
        use matrix_sdk::ruma::mxc_uri;
        let client = Client::builder()
            .homeserver_url("https://example.org/base/")
            .build()
            .await
            .unwrap();
        let uri = mxc_uri!("mxc://other.org/AbC123");
        let url = |thumbnail, authenticated| {
            media_url(&client, uri, thumbnail, authenticated)
                .unwrap()
                .to_string()
        };
        assert_eq!(
            url(None, true),
            "https://example.org/base/_matrix/client/v1/media/download/other.org/AbC123"
        );
        assert_eq!(
            url(None, false),
            "https://example.org/base/_matrix/media/v3/download/other.org/AbC123"
        );
        assert_eq!(
            url(Some(Thumb::scale((640, 480))), true),
            "https://example.org/base/_matrix/client/v1/media/thumbnail/other.org/AbC123?width=640&height=480&method=scale"
        );
        assert_eq!(
            url(Some(Thumb::crop((96, 96))), false),
            "https://example.org/base/_matrix/media/v3/thumbnail/other.org/AbC123?width=96&height=96&method=crop"
        );
        // Not an mxc address at all.
        let bad = <&MxcUri>::from("https://evil.example/x");
        assert_eq!(media_url(&client, bad, None, true), Err(Refused::Failed));
    }

    #[tokio::test]
    async fn local_send_queue_uri_reads_file_cache_and_never_fetches_over_http() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use matrix_sdk::ruma::mxc_uri;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = hits.clone();
        tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();
        let cached_source =
            MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/local-txn-1").to_owned());
        let expected = b"\xff\xd8\xff\xe0poster-bytes".to_vec();
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(
                &MediaRequestParameters {
                    source: cached_source.clone(),
                    format: MediaFormat::File,
                },
                expected.clone(),
                IgnoreMediaRetentionPolicy::Yes,
            )
            .await
            .unwrap();

        // Browser thumbnail fetches ask for `Some(Thumb::scale(..))`; local send-queue
        // media must still read the `MediaFormat::File` cache entry without hitting HTTP.
        let got = get(
            &client,
            &cached_source,
            Some(Thumb::scale((160, 120))),
            1024,
        )
        .await
        .unwrap();
        assert_eq!(got, expected);

        // Size cap still applies to cached local media.
        let too_big = get(&client, &cached_source, Some(Thumb::scale((160, 120))), 4).await;
        assert_eq!(too_big, Err(Refused::TooLarge(Some(expected.len() as u64))));

        // Uncached send-queue URIs fail cleanly without ever contacting the homeserver.
        let missing_source =
            MediaSource::Plain(mxc_uri!("mxc://send-queue.localhost/missing-txn").to_owned());
        let missing = get(
            &client,
            &missing_source,
            Some(Thumb::scale((160, 120))),
            1024,
        )
        .await;
        assert_eq!(missing, Err(Refused::Failed));

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "local send-queue URIs must never trigger HTTP requests"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn encrypted_media_ignores_plain_store_entry_in_get_and_save() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let plain: Vec<u8> = (0..1200u32).map(|n| (n % 251) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut secret = Vec::new();
        encryptor.read_to_end(&mut secret).unwrap();
        let keys = encryptor.finish();
        let client = serve_with(Arc::default(), secret).await;

        let uri = mxc_uri!("mxc://example.org/secret").to_owned();
        let plain_source = MediaSource::Plain(uri.clone());
        let plain_req = MediaRequestParameters {
            source: plain_source.clone(),
            format: MediaFormat::File,
        };
        let decoy = b"other-message-plain-bytes".to_vec();
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(&plain_req, decoy.clone(), IgnoreMediaRetentionPolicy::Yes)
            .await
            .unwrap();

        let encrypted = MediaSource::Encrypted(Box::new(EncryptedFile::new(
            uri,
            keys.encryption_info.clone(),
            keys.hashes.clone(),
        )));
        let got = get_within(
            &client,
            &encrypted,
            None,
            10_000,
            None,
            true,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(got, Ok(plain.clone()));

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-enc-cache-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved = save_to_dir(
            &client,
            &encrypted,
            dir.clone(),
            "secret.bin".to_owned(),
            10_000,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), plain);

        // The existing plain entry was neither returned nor overwritten.
        let still_cached = client
            .media_store()
            .lock()
            .await
            .unwrap()
            .get_media_content(&plain_req)
            .await
            .unwrap();
        assert_eq!(still_cached, Some(decoy));

        // A tampered remote response still fails even when a plain entry shares the URI.
        let tampered_uri = mxc_uri!("mxc://example.org/tampered").to_owned();
        let tampered_plain_req = MediaRequestParameters {
            source: MediaSource::Plain(tampered_uri.clone()),
            format: MediaFormat::File,
        };
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(
                &tampered_plain_req,
                b"decoy".to_vec(),
                IgnoreMediaRetentionPolicy::Yes,
            )
            .await
            .unwrap();
        let tampered = MediaSource::Encrypted(Box::new(EncryptedFile::new(
            tampered_uri,
            keys.encryption_info,
            keys.hashes,
        )));
        assert_eq!(
            get_within(
                &client,
                &tampered,
                None,
                10_000,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Err(Refused::Failed)
        );
        assert!(
            save_to_dir(
                &client,
                &tampered,
                dir.clone(),
                "tampered.bin".to_owned(),
                10_000,
                Duration::from_secs(5),
            )
            .await
            .is_err()
        );
        assert!(!dir.join("tampered.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn verified_encrypted_media_cache_keys_and_reserved_uri() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use matrix_sdk::ruma::events::room::{
            EncryptedFile, EncryptedFileHashAlgorithm, EncryptedFileHashes, EncryptedFileInfo,
            V2EncryptedFileInfo,
        };
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let plain: Vec<u8> = (0..1500u32).map(|n| (n % 239) as u8).collect();
        let mut input = std::io::Cursor::new(plain.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut ciphertext = Vec::new();
        encryptor.read_to_end(&mut ciphertext).unwrap();
        let keys = encryptor.finish();

        let hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits_bg = hits.clone();
        let body_bg = ciphertext.clone();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut socket, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let body = body_bg.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                            _ => return,
                        }
                    }
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();

        let uri = mxc_uri!("mxc://example.org/verified-photo").to_owned();
        let enc_file = EncryptedFile::new(
            uri.clone(),
            keys.encryption_info.clone(),
            keys.hashes.clone(),
        );
        let encrypted = MediaSource::Encrypted(Box::new(enc_file.clone()));
        let verified_req = verified_media_cache_request(&enc_file).expect("v2 encrypted key");

        // `cache = false` fetches and verifies without populating the verified store entry.
        let got_uncached = get_within(
            &client,
            &encrypted,
            None,
            10_000,
            None,
            false,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(got_uncached, Ok(plain.clone()));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            client
                .media_store()
                .lock()
                .await
                .unwrap()
                .get_media_content(&verified_req)
                .await
                .unwrap(),
            None
        );

        // Fetching with `cache = true` populates the verified store entry once.
        let got = get_within(
            &client,
            &encrypted,
            None,
            10_000,
            None,
            true,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(got, Ok(plain.clone()));
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Second `get_within` and `save_to_dir` hit the verified store with zero HTTP requests.
        let got_again = get_within(
            &client,
            &encrypted,
            None,
            10_000,
            None,
            true,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(got_again, Ok(plain.clone()));

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-verified-cache-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved = save_to_dir(
            &client,
            &encrypted,
            dir.clone(),
            "photo.bin".to_owned(),
            10_000,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), plain);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "second get and save_to_dir must hit the verified media cache without HTTP"
        );

        // Same URI with a different ciphertext hash, key, or IV must miss the verified cache.
        let EncryptedFileInfo::V2(v2) = &keys.encryption_info else {
            panic!("expected V2 encrypted file info");
        };
        let mut alt_hash_bytes: [u8; 32] = keys
            .hashes
            .get(&EncryptedFileHashAlgorithm::Sha256)
            .unwrap()
            .as_bytes()
            .try_into()
            .unwrap();
        alt_hash_bytes[0] ^= 0xFF;
        let diff_hash = EncryptedFile::new(
            uri.clone(),
            keys.encryption_info.clone(),
            EncryptedFileHashes::with_sha256(alt_hash_bytes),
        );

        let orig_k: [u8; 32] = v2.k.as_bytes().try_into().unwrap();
        let orig_iv: [u8; 16] = v2.iv.as_bytes().try_into().unwrap();
        let mut alt_k = orig_k;
        alt_k[0] ^= 0xFF;
        let diff_key = EncryptedFile::new(
            uri.clone(),
            EncryptedFileInfo::V2(V2EncryptedFileInfo::encode(alt_k, orig_iv)),
            keys.hashes.clone(),
        );

        let mut alt_iv = orig_iv;
        alt_iv[0] ^= 0xFF;
        let diff_iv = EncryptedFile::new(
            uri.clone(),
            EncryptedFileInfo::V2(V2EncryptedFileInfo::encode(orig_k, alt_iv)),
            keys.hashes.clone(),
        );

        assert_ne!(
            verified_media_cache_request(&diff_hash).unwrap().uri(),
            verified_req.uri()
        );
        assert_ne!(
            verified_media_cache_request(&diff_key).unwrap().uri(),
            verified_req.uri()
        );
        assert_ne!(
            verified_media_cache_request(&diff_iv).unwrap().uri(),
            verified_req.uri()
        );

        // Changing hash misses the cache, downloads from server, fails verification, and stores nothing.
        let before_diff_hash_hits = hits.load(Ordering::SeqCst);
        let diff_hash_req = verified_media_cache_request(&diff_hash).unwrap();
        assert_eq!(
            get_within(
                &client,
                &MediaSource::Encrypted(Box::new(diff_hash)),
                None,
                10_000,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Err(Refused::Failed)
        );
        assert!(hits.load(Ordering::SeqCst) > before_diff_hash_hits);
        assert_eq!(
            client
                .media_store()
                .lock()
                .await
                .unwrap()
                .get_media_content(&diff_hash_req)
                .await
                .unwrap(),
            None
        );

        // Changing key or IV misses the cache (re-fetches and decrypts to different bytes,
        // never returning the original cached plaintext).
        let before_diff_key_hits = hits.load(Ordering::SeqCst);
        let got_diff_key = get_within(
            &client,
            &MediaSource::Encrypted(Box::new(diff_key)),
            None,
            10_000,
            None,
            true,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert!(hits.load(Ordering::SeqCst) > before_diff_key_hits);
        assert_ne!(got_diff_key, plain);

        let before_diff_iv_hits = hits.load(Ordering::SeqCst);
        let got_diff_iv = get_within(
            &client,
            &MediaSource::Encrypted(Box::new(diff_iv)),
            None,
            10_000,
            None,
            true,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert!(hits.load(Ordering::SeqCst) > before_diff_iv_hits);
        assert_ne!(got_diff_iv, plain);

        // A plain (or encrypted) message naming the reserved verified-media server name is
        // refused before any store lookup or HTTP call, even when that exact key is cached.
        let before_reserved_hits = hits.load(Ordering::SeqCst);
        let reserved_plain = verified_req.source.clone();
        assert_eq!(
            get_within(
                &client,
                &reserved_plain,
                None,
                10_000,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Err(Refused::Failed)
        );
        assert!(
            save_to_dir(
                &client,
                &reserved_plain,
                dir.clone(),
                "reserved.bin".to_owned(),
                10_000,
                Duration::from_secs(5),
            )
            .await
            .is_err()
        );
        let upper_reserved = MediaSource::Plain(matrix_sdk::ruma::OwnedMxcUri::from(
            verified_req
                .uri()
                .as_str()
                .replace(VERIFIED_MEDIA_CACHE_SERVER, "VERIFIED-MEDIA.INVALID"),
        ));
        let upper_req = MediaRequestParameters {
            source: upper_reserved.clone(),
            format: MediaFormat::File,
        };
        assert_eq!(
            get_within(
                &client,
                &upper_reserved,
                None,
                10_000,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Err(Refused::Failed)
        );
        assert_eq!(
            client
                .media_store()
                .lock()
                .await
                .unwrap()
                .get_media_content(&upper_req)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before_reserved_hits,
            "reserved verified-media URIs must never trigger HTTP requests"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn encrypted_local_send_queue_echo_reads_from_store_in_get_and_save() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk::ruma::mxc_uri;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = hits.clone();
        tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();

        let local_bytes = b"local-encrypted-echo-bytes".to_vec();
        let mut input = std::io::Cursor::new(local_bytes.clone());
        let mut encryptor = AttachmentEncryptor::new(&mut input);
        let mut sink = Vec::new();
        encryptor.read_to_end(&mut sink).unwrap();
        let keys = encryptor.finish();
        let encrypted_echo = MediaSource::Encrypted(Box::new(EncryptedFile::new(
            mxc_uri!("mxc://send-queue.localhost/enc-echo-1").to_owned(),
            keys.encryption_info,
            keys.hashes,
        )));
        client
            .media_store()
            .lock()
            .await
            .unwrap()
            .add_media_content(
                &MediaRequestParameters {
                    source: encrypted_echo.clone(),
                    format: MediaFormat::File,
                },
                local_bytes.clone(),
                IgnoreMediaRetentionPolicy::Yes,
            )
            .await
            .unwrap();

        assert_eq!(
            get_within(
                &client,
                &encrypted_echo,
                None,
                1024,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Ok(local_bytes.clone())
        );
        assert_eq!(
            get_within(
                &client,
                &encrypted_echo,
                Some(Thumb::scale((160, 120))),
                1024,
                None,
                true,
                Duration::from_secs(5),
            )
            .await,
            Ok(local_bytes.clone())
        );

        let dir = std::env::temp_dir().join(format!(
            "matrix-rat-enc-echo-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved = save_to_dir(
            &client,
            &encrypted_echo,
            dir.clone(),
            "echo.bin".to_owned(),
            1024,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), local_bytes);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "local send-queue URIs must never trigger HTTP requests"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn blocking_decode_slot_stays_held_past_outer_timeout() {
        let slots = Arc::new(Semaphore::new(1));
        let entered = Arc::new(tokio::sync::Notify::new());
        let (tx_release, rx_release) = tokio::sync::oneshot::channel::<()>();

        let permit = slots.clone().acquire_owned().await.unwrap();
        let entered_bg = entered.clone();
        let handle = spawn_blocking_holding_slot(permit, move || {
            entered_bg.notify_one();
            let _ = rx_release.blocking_recv();
            42usize
        });

        entered.notified().await;
        let timed_out = tokio::time::timeout(Duration::from_millis(20), handle).await;
        assert!(timed_out.is_err(), "outer wait should time out");
        assert_eq!(
            slots.available_permits(),
            0,
            "slot must stay held while blocking work is still running"
        );

        let _ = tx_release.send(());
        let reacquired = tokio::time::timeout(Duration::from_secs(5), slots.acquire()).await;
        assert!(
            reacquired.is_ok(),
            "slot must be released once blocking work exits"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_emote_rejects_invalid_mxc_without_network_request() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let sent = Arc::new(AtomicU64::new(0));
        let client = serve(sent.clone()).await;
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, tx);
        media.fetch_emote("https://example.invalid/not-mxc".to_owned());
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("emote reply should arrive immediately")
            .expect("channel open");
        assert!(
            matches!(
                event,
                MatrixEvent::EmotePicture { ref url, result: Err(ref msg) }
                    if url == "https://example.invalid/not-mxc" && msg == FAILED
            ),
            "expected EmotePicture Err(FAILED), got {event:?}"
        );
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "invalid emote mxc must not hit the homeserver"
        );
    }

    #[test]
    fn browser_thumbnail_policy_uses_smaller_bounds_and_prefers_thumbnails() {
        assert_eq!(pixel_limit(false, false), THUMBNAIL_PIXELS);
        assert_eq!(pixel_limit(false, true), FULL_PIXELS);
        assert_eq!(pixel_limit(true, false), BROWSER_THUMBNAIL_PIXELS);
        assert_eq!(pixel_limit(true, true), BROWSER_FULL_PIXELS);
        assert!(BROWSER_THUMBNAIL_PIXELS.0 < THUMBNAIL_PIXELS.0);
        assert!(BROWSER_FULL_PIXELS.0 < FULL_PIXELS.0);

        // Native skips server thumbnails for declared-small inline files; browser never does.
        assert!(fetch_small_file_directly(false, Some(SMALL_FILE), false));
        assert!(!fetch_small_file_directly(
            false,
            Some(SMALL_FILE + 1),
            false
        ));
        assert!(!fetch_small_file_directly(false, Some(SMALL_FILE), true));
        assert!(!fetch_small_file_directly(true, Some(1024), false));
        assert!(!fetch_small_file_directly(true, Some(SMALL_FILE), false));

        // Thumbnail plan across native/browser, inline/viewer, plain/encrypted, and
        // presence of a sender thumbnail.
        assert_eq!(
            thumbnail_plan(false, false, true, true, None),
            ThumbnailPlan::SenderThumbnail
        );
        assert_eq!(
            thumbnail_plan(false, false, false, false, None),
            ThumbnailPlan::ServerThumbnail(THUMBNAIL_PIXELS)
        );
        assert_eq!(
            thumbnail_plan(false, false, false, true, None),
            ThumbnailPlan::FullOnly
        );
        // Native viewer always fetches the whole file (even when a sender thumbnail exists).
        assert_eq!(
            thumbnail_plan(false, true, true, true, None),
            ThumbnailPlan::FullOnly
        );
        assert_eq!(
            thumbnail_plan(false, true, false, false, None),
            ThumbnailPlan::FullOnly
        );
        // Browser inline: encrypted uses sender thumbnail, unencrypted prefers bounded
        // server thumbnail (160x120 by default, or dynamic device-pixel target).
        assert_eq!(
            thumbnail_plan(true, false, true, true, None),
            ThumbnailPlan::SenderThumbnail
        );
        assert_eq!(
            thumbnail_plan(true, false, true, false, None),
            ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
        );
        assert_eq!(
            thumbnail_plan(true, false, false, false, None),
            ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
        );
        assert_eq!(
            thumbnail_plan(true, false, false, false, Some((1080, 648))),
            ThumbnailPlan::ServerThumbnail((1080, 648))
        );
        assert_eq!(
            thumbnail_plan(true, false, false, true, None),
            ThumbnailPlan::FullOnly
        );
        // Browser viewer: encrypted uses sender thumbnail when present, full only when absent;
        // unencrypted uses bounded server thumbnail (480x360 by default, or viewport device pixels).
        assert_eq!(
            thumbnail_plan(true, true, true, true, None),
            ThumbnailPlan::SenderThumbnail
        );
        assert_eq!(
            thumbnail_plan(true, true, false, true, None),
            ThumbnailPlan::FullOnly
        );
        assert_eq!(
            thumbnail_plan(true, true, false, false, None),
            ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
        );
        assert_eq!(
            thumbnail_plan(true, true, true, false, None),
            ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
        );
        assert_eq!(
            thumbnail_plan(true, true, true, false, Some((1170, 2048))),
            ThumbnailPlan::ServerThumbnail((1170, 2048))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn browser_viewer_fetches_encrypted_sender_thumbnail_first_and_falls_back_when_absent() {
        use matrix_sdk::ruma::events::room::EncryptedFile;
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypt = |plain: &[u8]| {
            let mut input = std::io::Cursor::new(plain);
            let mut enc = AttachmentEncryptor::new(&mut input);
            let mut cipher = Vec::new();
            enc.read_to_end(&mut cipher).unwrap();
            let keys = enc.finish();
            (cipher, keys)
        };
        let (thumb_cipher, thumb_keys) = encrypt(b"THUMB-BYTES");
        let (full_cipher, full_keys) = encrypt(b"FULL-ORIGINAL-BYTES");
        let thumb_len = thumb_cipher.len() as u64;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let thumb_body = Arc::new(thumb_cipher);
        let full_body = Arc::new(full_cipher);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let thumb_body = thumb_body.clone();
                let full_body = full_body.clone();
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                            _ => return,
                        }
                    }
                    let req = String::from_utf8_lossy(&req);
                    let path = req.split(' ').nth(1).unwrap_or("");
                    let body: &[u8] = if path.ends_with("/thumb") {
                        &thumb_body
                    } else if path.ends_with("/full") {
                        &full_body
                    } else {
                        let _ = socket
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(body).await;
                });
            }
        });

        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();
        let enc_source = |url: &str, info, hashes| {
            let file = EncryptedFile::new(<&MxcUri>::from(url).to_owned(), info, hashes);
            MediaSource::Encrypted(Box::new(file))
        };
        let with_thumb = MediaRef {
            full: enc_source(
                "mxc://example.org/full",
                full_keys.encryption_info.clone(),
                full_keys.hashes.clone(),
            ),
            thumbnail: Some((
                enc_source(
                    "mxc://example.org/thumb",
                    thumb_keys.encryption_info.clone(),
                    thumb_keys.hashes.clone(),
                ),
                Some(thumb_len),
            )),
        };
        let without_thumb = MediaRef {
            full: enc_source(
                "mxc://example.org/full",
                full_keys.encryption_info.clone(),
                full_keys.hashes.clone(),
            ),
            thumbnail: None,
        };

        // Browser viewer with sender thumbnail: uses sender thumbnail instead of full original.
        assert_eq!(
            download_for(&client, &with_thumb, Some(5_000_000), true, true, None)
                .await
                .unwrap(),
            b"THUMB-BYTES"
        );
        // Native viewer with sender thumbnail: still fetches the full original.
        assert_eq!(
            download_for(&client, &with_thumb, Some(5_000_000), true, false, None)
                .await
                .unwrap(),
            b"FULL-ORIGINAL-BYTES"
        );
        // Browser viewer without a sender thumbnail: falls back to full original.
        assert_eq!(
            download_for(&client, &without_thumb, Some(5_000_000), true, true, None)
                .await
                .unwrap(),
            b"FULL-ORIGINAL-BYTES"
        );
    }

    /// Uploads a PNG into an unencrypted room of the test user, then checks that the
    /// worker presents it as a picture and can fetch and decode both the small version
    /// and the whole file. Setup as for the other end-to-end tests:
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn uploaded_picture_is_fetched_and_decoded() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        // The upload is done by a plain SDK client: the app cannot send pictures yet.
        let uploader = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        uploader
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat image test")
            .send()
            .await
            .unwrap();
        uploader.sync_once(SyncSettings::default()).await.unwrap();
        let room = uploader
            .joined_rooms()
            .into_iter()
            .find(|room| !room.encryption_state().is_encrypted())
            .expect("the test user has joined an unencrypted room");
        let name = format!("rat-{}.png", std::process::id());
        let mut png = Vec::new();
        images::demo_picture(1200, 700)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let uploaded = png.clone();
        room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
            .await
            .unwrap();
        let room_id = room.room_id().to_string();

        let root = std::env::temp_dir().join(format!("matrix-rat-image-{}", std::process::id()));
        let downloads = root.join("downloads");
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
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut opened = false;
            let mut requested = false;
            let mut small = None;
            let mut whole = None;
            let mut saved = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !opened => {
                        if rooms.iter().any(|room| room.id == room_id) {
                            opened = true;
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room_id.clone(),
                                generation: 1,
                            });
                        }
                    }
                    MatrixEvent::Timeline { messages, .. } if !requested => {
                        let found = messages
                            .iter()
                            .filter_map(|m| m.image.as_ref())
                            .find(|image| image.name == name);
                        if let Some(image) = found {
                            requested = true;
                            assert!(image.key.starts_with("mxc://"));
                            let ImageSource::Matrix(media) = &image.source else {
                                panic!("not a Matrix source");
                            };
                            // The duplicate is dropped while the first one is running;
                            // from the cache the first may be done before the second is
                            // read, and is then fetched again (checked below).
                            for full in [false, true, true] {
                                handle.send(MatrixCmd::FetchImage {
                                    key: image.key.clone(),
                                    media: media.clone(),
                                    size: image.size,
                                    full,
                                    max_pixels: None,
                                });
                            }
                            handle.send(MatrixCmd::SaveFile {
                                file: image.attachment().expect("can be saved"),
                                to: SaveTo::Dir(downloads.clone()),
                                open: false,
                                max_bytes: None,
                            });
                        }
                    }
                    MatrixEvent::Image { full, result, .. } => {
                        let decoded = result.expect("picture could not be loaded");
                        let size = (decoded.pixels.width(), decoded.pixels.height());
                        if full {
                            // A second answer is only a fetch that came after the first
                            // had ended: it must be the same picture.
                            if let Some((original, first)) = &whole {
                                assert_eq!(
                                    (original, *first),
                                    (&decoded.original, size),
                                    "fetched twice, differently"
                                );
                            }
                            whole = Some((decoded.original, size));
                        } else {
                            small = Some((decoded.original, size));
                        }
                    }
                    MatrixEvent::FileSaved { result, .. } => {
                        saved = Some(result.expect("file could not be saved"));
                    }
                    _ => {}
                }
                if let (Some(small), Some(whole), Some(saved)) = (small, whole, &saved) {
                    return (small, whole, saved.clone());
                }
            }
        };
        let (small, whole, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the picture");
        // The whole file as uploaded; the small version within the thumbnail bounds
        // and of the same shape.
        assert_eq!(whole, ((1200, 700), (1200, 700)));
        let (_, (width, height)) = small;
        assert!(width <= THUMBNAIL_PIXELS.0 && height <= THUMBNAIL_PIXELS.1);
        assert!((width * 700).abs_diff(height * 1200) <= 1200, "{small:?}");
        // The saved file is the upload, byte for byte, under its own name.
        let Saved::Path(saved) = saved else {
            panic!("expected Saved::Path, got {saved:?}");
        };
        assert_eq!(saved, downloads.join(&name));
        assert_eq!(std::fs::read(&saved).unwrap(), uploaded);
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Uploads a PNG into an unencrypted room, has the worker show it and fetch its small
    /// version (which the SDK caches), and then asks the doctor's question: the stores
    /// have sizes and the cached media counts the picture, with a size above zero. Setup
    /// as for the other end-to-end tests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn doctor_store_sizes_and_media_metrics_report_a_cached_picture() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let uploader = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        uploader
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat doctor test")
            .send()
            .await
            .unwrap();
        uploader.sync_once(SyncSettings::default()).await.unwrap();
        let room = uploader
            .joined_rooms()
            .into_iter()
            .find(|room| !room.encryption_state().is_encrypted())
            .expect("the test user has joined an unencrypted room");
        let name = format!("rat-doctor-{}.png", std::process::id());
        let mut png = Vec::new();
        images::demo_picture(640, 480)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
            .await
            .unwrap();
        let room_id = room.room_id().to_string();

        let root = std::env::temp_dir().join(format!("matrix-rat-doctor-{}", std::process::id()));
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
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut opened = false;
            let mut fetched = false;
            let mut generation = 0u64;
            let mut sizes = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !opened => {
                        if rooms.iter().any(|room| room.id == room_id) {
                            opened = true;
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room_id.clone(),
                                generation: 1,
                            });
                        }
                    }
                    MatrixEvent::Timeline { messages, .. } if !fetched => {
                        let found = messages
                            .iter()
                            .filter_map(|m| m.image.as_ref())
                            .find(|image| image.name == name);
                        if let Some(image) = found {
                            fetched = true;
                            let ImageSource::Matrix(media) = &image.source else {
                                panic!("not a Matrix source");
                            };
                            handle.send(MatrixCmd::FetchImage {
                                key: image.key.clone(),
                                media: media.clone(),
                                size: image.size,
                                full: false,
                                max_pixels: None,
                            });
                        }
                    }
                    MatrixEvent::Image { result, .. } if generation == 0 => {
                        result.expect("picture could not be loaded");
                        generation = 7;
                        handle.send(MatrixCmd::MeasureStores { generation });
                    }
                    MatrixEvent::DoctorStoreSizes {
                        generation: g,
                        sizes: found,
                    } => {
                        assert_eq!(g, generation, "an answer for another request");
                        sizes = Some(found.expect("the sizes could not be read"));
                    }
                    MatrixEvent::DoctorMediaMetrics {
                        generation: g,
                        metrics,
                    } => {
                        assert_eq!(g, generation, "an answer for another request");
                        let metrics = metrics.expect("the media could not be measured");
                        // The cache may not hold the event yet: ask again a few times.
                        if metrics.images.count == 0 && generation < 12 {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            generation += 1;
                            handle.send(MatrixCmd::MeasureStores { generation });
                            continue;
                        }
                        return (sizes.expect("sizes came before the media"), metrics);
                    }
                    _ => {}
                }
            }
        };
        let (sizes, metrics) = tokio::time::timeout(Duration::from_secs(90), wait)
            .await
            .expect("timed out waiting for the doctor's measurements");
        // SQLite tells all four of its sizes, each above zero once the app has synced.
        for (label, size) in [
            ("state", sizes.state),
            ("crypto", sizes.crypto),
            ("event cache", sizes.event_cache),
            ("media", sizes.media),
        ] {
            assert!(size.is_some_and(|bytes| bytes > 0), "{label}: {size:?}");
        }
        assert!(metrics.total_count >= 1, "{metrics:?}");
        assert!(metrics.total_size > 0, "{metrics:?}");
        assert!(metrics.images.count >= 1, "{metrics:?}");
        assert!(metrics.images.size > 0, "{metrics:?}");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Sends an audio file into an unencrypted room of the test user, then checks that
    /// the worker presents it as audio with its type kept, and fetches it into a private
    /// file of its own to be played, and (for the browser) as its bytes. Setup as for the
    /// other end-to-end tests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn uploaded_audio_is_fetched_into_a_private_file() {
        use std::os::unix::fs::PermissionsExt;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let sender = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        sender
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat audio test")
            .send()
            .await
            .unwrap();
        sender.sync_once(SyncSettings::default()).await.unwrap();
        let room = sender
            .joined_rooms()
            .into_iter()
            .find(|room| !room.encryption_state().is_encrypted())
            .expect("the test user has joined an unencrypted room");
        // Not a real sound: nothing plays it here, only its bytes are compared.
        let name = format!("../rat-{}.ogg", std::process::id());
        let sound: Vec<u8> = b"OggS"
            .iter()
            .copied()
            .chain((0..20_000u32).map(|n| (n % 251) as u8))
            .collect();
        let ogg: mime::Mime = "audio/ogg".parse().unwrap();
        room.send_attachment(&name, &ogg, sound.clone(), AttachmentConfig::new())
            .await
            .unwrap();
        let room_id = room.room_id().to_string();

        let root = std::env::temp_dir().join(format!("matrix-rat-audio-{}", std::process::id()));
        let dir = root.join("run").join("it-audio");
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
            homeserver,
            username,
            password: password.into(),
        });
        let wait = async {
            let mut opened = false;
            let mut requested = false;
            let mut browser_ask = None;
            let mut fetched_file = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !opened => {
                        if rooms.iter().any(|room| room.id == room_id) {
                            opened = true;
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room_id.clone(),
                                generation: 1,
                            });
                        }
                    }
                    MatrixEvent::Timeline { messages, .. } if !requested => {
                        let found = messages
                            .iter()
                            .filter_map(|m| m.file.as_ref())
                            .find(|file| {
                                file.name.ends_with(&name[3..])
                                    && file.kind == crate::model::MediaKind::Audio
                            });
                        if let Some(file) = found {
                            requested = true;
                            let meta = file.audio.as_ref().expect("audio is described");
                            assert_eq!(meta.mime.as_deref(), Some("audio/ogg"));
                            // The first is given up for the second (unless it was done
                            // before the second was asked for); the second is answered.
                            for id in [1, 2] {
                                handle.send(MatrixCmd::FetchAudio {
                                    id,
                                    file: file.clone(),
                                    dir: Some(dir.clone()),
                                });
                            }
                            // The browser's way: the bytes, after the file.
                            browser_ask = Some(file.clone());
                        }
                    }
                    MatrixEvent::AudioFetched {
                        id: 2,
                        result: Ok(Fetched::File(file)),
                    } => {
                        fetched_file = Some(file);
                        if let Some(file) = browser_ask.take() {
                            handle.send(MatrixCmd::FetchAudio {
                                id: 3,
                                file,
                                dir: None,
                            });
                        }
                    }
                    MatrixEvent::AudioFetched {
                        id: 3,
                        result: Ok(Fetched::Bytes(bytes)),
                    } => {
                        let file = fetched_file.take().expect("the file came first");
                        return (file, bytes);
                    }
                    MatrixEvent::AudioFetched { id: 2 | 3, result } => {
                        panic!("the sound could not be fetched: {result:?}");
                    }
                    _ => {}
                }
            }
        };
        let (fetched, bytes) = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the sound");
        assert_eq!(bytes, sound);
        assert_eq!(std::fs::read(fetched.path()).unwrap(), sound);
        let mode = std::fs::metadata(fetched.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fetched.path().parent(), Some(dir.as_path()));
        let file_name = fetched
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            file_name.starts_with("play-") && file_name.ends_with(".ogg"),
            "{file_name}"
        );
        let path = fetched.path().to_owned();
        drop(fetched);
        assert!(!path.exists());
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(root);
    }

    /// Gives an unencrypted room of the test user a picture, then checks that the
    /// room list reports it and that the worker fetches it as a small square.
    /// Setup as for the other end-to-end tests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn room_avatar_is_reported_and_fetched() {
        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let uploader = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        uploader
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat avatar test")
            .send()
            .await
            .unwrap();
        uploader.sync_once(SyncSettings::default()).await.unwrap();
        let mut png = Vec::new();
        images::demo_picture(300, 200)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // A room of its own, so the test user is certainly allowed to set the picture.
        let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
        request.name = Some(format!("Avatar test {}", std::process::id()));
        let own_room = uploader.create_room(request).await.unwrap();
        own_room
            .upload_avatar(&mime::IMAGE_PNG, png.clone(), None)
            .await
            .expect("the picture of an own room can be set");
        let room_id = own_room.room_id().to_string();

        let root = std::env::temp_dir().join(format!("matrix-rat-avatar-{}", std::process::id()));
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
            homeserver,
            username,
            password: password.into(),
        });
        let wait = async {
            let mut asked = None;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if asked.is_none() => {
                        let avatar = rooms
                            .iter()
                            .find(|room| room.id == room_id)
                            .and_then(|room| room.avatar.clone());
                        if let Some(url) = avatar {
                            assert!(url.starts_with("mxc://"));
                            // Opening a room is what gets the worker's room machinery
                            // going in the app; the fetch itself needs no open room.
                            handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                            handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                            asked = Some(url);
                        }
                    }
                    MatrixEvent::Avatar { url, result } => {
                        assert_eq!(Some(&url), asked.as_ref());
                        return result.expect("avatar could not be loaded");
                    }
                    _ => {}
                }
            }
        };
        let avatar = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for the avatar");
        // A square, whatever the shape of the upload, and no larger than kept.
        let (width, height) = (avatar.pixels.width(), avatar.pixels.height());
        assert_eq!(width, height);
        assert!(width > 0 && width <= AVATAR_PIXELS.0, "{width}");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = own_room.leave().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_download_gets_a_clean_name_a_safe_type_and_keeps_the_limit() {
        let mut png = Vec::new();
        images::demo_picture(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let limit = files::LARGE_FILE;
        let kept = |name: &str, hint: Option<&str>, bytes: Vec<u8>, limit: u64| {
            to_download(name, hint, Downloaded::Kept(bytes), limit)
        };
        let Saved::Bytes { name, mime, data } =
            kept("../../.hidden/photo", None, png.clone(), limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(name, "photo");
        assert_eq!(mime, "image/png");
        assert_eq!(data.to_vec(), png);

        let Saved::Bytes { name, mime, data } = kept(
            "../dir/voice\x1b[31m",
            Some("audio/ogg"),
            vec![0, 1, 2, 3],
            limit,
        )
        .expect("under limit") else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(name, "voice[31m");
        assert_eq!(mime, "audio/ogg");
        assert_eq!(data.to_vec(), [0, 1, 2, 3]);

        // Active document types are downgraded to application/octet-stream so a download
        // Blob never holds scriptable HTML/SVG/XML in our origin (M1).
        for (raw, body) in [
            (
                "invoice.html",
                b"<html><script>alert(1)</script></html>".as_slice(),
            ),
            ("x.svg", b"<svg onload=alert(1)/>".as_slice()),
            ("x.xml", b"<?xml version=\"1.0\"?><root/>".as_slice()),
        ] {
            let Saved::Bytes { mime, .. } =
                kept(raw, None, body.to_vec(), limit).expect("under limit")
            else {
                panic!("expected Saved::Bytes");
            };
            assert_eq!(mime, "application/octet-stream", "{raw}");
        }
        // A non-audio or wildcard hint from the sender is ignored (M1).
        let Saved::Bytes { mime, .. } =
            kept("voice", Some("text/html"), vec![0, 1, 2, 3], limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "application/octet-stream");
        let Saved::Bytes { mime, .. } =
            kept("voice", Some("audio/*"), vec![0, 1, 2, 3], limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "application/octet-stream");
        // A type that is neither audio nor active: only the audio check keeps it out.
        let Saved::Bytes { mime, .. } =
            kept("voice", Some("application/pdf"), vec![0, 1, 2, 3], limit).expect("under limit")
        else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "application/octet-stream");
        // An audio type is taken whatever its case, spaces and parameters.
        let Saved::Bytes { mime, .. } = kept(
            "voice",
            Some(" AUDIO/OGG; codecs=opus "),
            vec![0, 1, 2, 3],
            limit,
        )
        .expect("under limit") else {
            panic!("expected Saved::Bytes");
        };
        assert_eq!(mime, "audio/ogg");

        // Weak magic-byte prefixes in text files do not win over the extension (L1).
        for (raw, body) in [
            ("priorities.txt", b"P1 - fix login\n".as_slice()),
            ("bmw.txt", b"BMW service log\n".as_slice()),
        ] {
            let Saved::Bytes { mime, .. } =
                kept(raw, None, body.to_vec(), limit).expect("under limit")
            else {
                panic!("expected Saved::Bytes");
            };
            assert_eq!(mime, "text/plain", "{raw}");
        }

        let err = kept(
            "../secret/huge.bin",
            None,
            vec![0u8; files::LARGE_FILE as usize + 1],
            limit,
        )
        .expect_err("over phone browser limit");
        assert!(err.starts_with("huge.bin is too large"), "{err}");
        assert!(err.contains("100 MB"), "{err}");

        // Higher desktop limit accepts a payload larger than the phone cap.
        assert!(
            kept(
                "clip.bin",
                None,
                vec![0u8; files::LARGE_FILE as usize + 1],
                files::DESKTOP_DOWNLOAD_LIMIT,
            )
            .is_ok()
        );
        // Custom smaller limit enforces the caller's cap and names it in the error.
        let custom_err =
            kept("clip.bin", None, vec![0u8; 2_000_001], 2_000_000).expect_err("over caller limit");
        assert!(custom_err.contains("2.0 MB"), "{custom_err}");
    }

    /// Uploads a file with a path-bearing name and saves it with [`SaveTo::Download`],
    /// checking that the worker returns its exact bytes under a cleaned name with its
    /// content type and writes nothing to disk. Setup as for the other end-to-end tests.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn uploaded_file_is_saved_into_bytes() {
        use matrix_sdk::attachment::AttachmentConfig;
        use matrix_sdk::config::SyncSettings;

        use super::super::{MatrixCmd, spawn};
        use crate::paths::Paths;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

        let uploader = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        uploader
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat save-bytes test")
            .send()
            .await
            .unwrap();
        uploader.sync_once(SyncSettings::default()).await.unwrap();
        let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
        request.name = Some(format!("Save bytes test {}", std::process::id()));
        let own_room = uploader.create_room(request).await.unwrap();
        let raw_name = format!("../secret/rat-save-{}.txt", std::process::id());
        let expected_name = format!("rat-save-{}.txt", std::process::id());
        let payload = format!("saved into bytes {}", std::process::id()).into_bytes();
        own_room
            .send_attachment(
                &raw_name,
                &mime::TEXT_PLAIN,
                payload.clone(),
                AttachmentConfig::new(),
            )
            .await
            .unwrap();
        let room_id = own_room.room_id().to_string();

        let root =
            std::env::temp_dir().join(format!("matrix-rat-save-bytes-{}", std::process::id()));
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
            homeserver,
            username,
            password: password.into(),
        });

        let wait = async {
            let mut opened = false;
            let mut requested = false;
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::Error(err)
                    | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms) if !opened => {
                        if rooms.iter().any(|room| room.id == room_id) {
                            opened = true;
                            handle.send(MatrixCmd::OpenRoom {
                                room_id: room_id.clone(),
                                generation: 1,
                            });
                        }
                    }
                    MatrixEvent::Timeline { messages, .. } if !requested => {
                        let found = messages
                            .iter()
                            .filter_map(|m| m.file.as_ref())
                            .find(|file| file.name.contains(&expected_name));
                        if let Some(file) = found {
                            // Prove the uncleaned path-bearing name reached the worker, so
                            // the assertion below tests worker-side cleaning rather than
                            // SDK/server stripping.
                            assert_eq!(file.name, raw_name);
                            requested = true;
                            handle.send(MatrixCmd::SaveFile {
                                file: file.clone(),
                                to: SaveTo::Download,
                                open: true,
                                max_bytes: Some(files::LARGE_FILE),
                            });
                        }
                    }
                    MatrixEvent::FileSaved { open, result, .. } => {
                        return (open, result.expect("file could not be saved into bytes"));
                    }
                    _ => {}
                }
            }
        };
        let (open, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("timed out waiting for Saved::Bytes");
        assert!(open);
        let Saved::Bytes { name, mime, data } = saved else {
            panic!("expected Saved::Bytes, got {saved:?}");
        };
        assert_eq!(name, expected_name);
        assert_eq!(mime, "text/plain");
        assert_eq!(data.to_vec(), payload);

        // Nothing named after the attachment was written under `root`.
        fn contains_name(dir: &std::path::Path, needle: &str) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_name().to_string_lossy().contains(needle) {
                    return true;
                }
                if path.is_dir() && contains_name(&path, needle) {
                    return true;
                }
            }
            false
        }
        assert!(
            !contains_name(&root, &expected_name),
            "SaveTo::Download wrote {expected_name} under {}",
            root.display()
        );

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = own_room.leave().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Sends an encrypted picture (`m.image`, `MediaSource::Encrypted`) into an encrypted
    /// room and verifies `MatrixCmd::SaveFile` decrypts and returns the exact original
    /// bytes both for `SaveTo::Download` (`Saved::Bytes`) and `SaveTo::Dir` (`Saved::Path`).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn encrypted_picture_is_saved_as_exact_original_bytes_and_file() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;

        use super::super::MatrixCmd;
        use super::super::manage::tests::{ServerWorker, test_server_and_accounts};
        use super::super::manage::{ManageCmd, ManageEvent};
        use crate::model::ImageSource;

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let mut alice = ServerWorker::login("enc-pic-dl", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();
        let dl_dir =
            std::env::temp_dir().join(format!("matrix-rat-enc-pic-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dl_dir);
        std::fs::create_dir_all(&dl_dir).unwrap();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat enc-pic {tag}"),
                topic: None,
                alias: None,
                encrypted: true,
            });
            let room_id = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match alice.events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err)
                        | MatrixEvent::Error(err)
                        | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) => {
                            break result.expect("create encrypted room failed");
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out creating encrypted room");
            cleanup_rooms.push(room_id.clone());

            alice.handle.send(MatrixCmd::OpenRoom {
                room_id: room_id.clone(),
                generation: 1,
            });

            let mut png = Vec::new();
            crate::images::demo_picture(96, 64)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            let file_name = format!("enc-original-{tag}.png");
            alice.handle.send(MatrixCmd::SendFiles {
                metadata: crate::picture_metadata::Metadata::Keep,
                send: 1,
                room_id: room_id.clone(),
                files: vec![
                    crate::files::Source::Bytes {
                        name: file_name.clone(),
                        mime: "image/png".to_owned(),
                        data: png.clone().into(),
                        video: None,
                        small: None,
                    }
                    .into(),
                ],
                caption: None,
                reply_to: None,
                noted: Vec::new(),
            });

            let attachment = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match alice.events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err)
                        | MatrixEvent::Error(err)
                        | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        MatrixEvent::Timeline {
                            room_id: rid,
                            messages,
                            ..
                        } if rid == room_id => {
                            if let Some(info) = messages.iter().find_map(|m| {
                                m.event_id()?;
                                m.image.as_ref().filter(|img| img.name == file_name)
                            }) {
                                assert!(
                                    matches!(
                                        &info.source,
                                        ImageSource::Matrix(src)
                                            if matches!(src.full, MediaSource::Encrypted(_))
                                    ),
                                    "expected encrypted MediaSource, got {:?}",
                                    info.source
                                );
                                let att = info.attachment().expect("encrypted image attachment");
                                assert!(matches!(*att.source, MediaSource::Encrypted(_)));
                                break att;
                            }
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for encrypted picture in timeline");

            // 1. SaveTo::Download -> Saved::Bytes with exact original bytes, name, safe image MIME.
            alice.handle.send(MatrixCmd::SaveFile {
                file: attachment.clone(),
                to: SaveTo::Download,
                open: false,
                max_bytes: Some(files::LARGE_FILE),
            });
            let downloaded = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match alice.events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err)
                        | MatrixEvent::Error(err)
                        | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        MatrixEvent::FileSaved { open, result, .. } => {
                            assert!(!open);
                            break result.expect("SaveTo::Download failed");
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for SaveTo::Download");
            let Saved::Bytes { name, mime, data } = downloaded else {
                panic!("expected Saved::Bytes, got {downloaded:?}");
            };
            assert_eq!(name, file_name);
            assert_eq!(mime, "image/png");
            assert_eq!(data.to_vec(), png);

            // 2. SaveTo::Dir -> Saved::Path with exact original bytes on disk.
            alice.handle.send(MatrixCmd::SaveFile {
                file: attachment,
                to: SaveTo::Dir(dl_dir.clone()),
                open: false,
                max_bytes: None,
            });
            let written = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    match alice.events.recv().await.expect("worker stopped") {
                        MatrixEvent::LoginFailed(err)
                        | MatrixEvent::Error(err)
                        | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                        MatrixEvent::FileSaved { open, result, .. } => {
                            assert!(!open);
                            break result.expect("SaveTo::Dir failed");
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("timed out waiting for SaveTo::Dir");
            let Saved::Path(path) = written else {
                panic!("expected Saved::Path, got {written:?}");
            };
            assert!(path.starts_with(&dl_dir), "{}", path.display());
            assert_eq!(std::fs::read(&path).unwrap(), png);
        })
        .catch_unwind()
        .await;

        let _ = std::fs::remove_dir_all(&dl_dir);
        alice.cleanup(&cleanup_rooms).await;
        if let Err(payload) = outcome {
            std::panic::resume_unwind(payload);
        }
    }

    /// A4-6: A panic inside a `Media::save` task clears `Media::busy` (allowing immediate
    /// retry) and still delivers `MatrixEvent::FileSaved { result: Err(_) }` so `App::saving`
    /// never stays wedged.
    #[tokio::test]
    async fn panicked_media_save_clears_busy_and_sends_failure() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(client, tx);

        media.spawn_save_work("file-1".to_owned(), true, async {
            panic!("synthetic media save panic");
        });

        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for FileSaved failure")
            .expect("events closed");
        match event {
            MatrixEvent::FileSaved { key, open, result } => {
                assert_eq!(key, "file-1");
                assert!(open);
                assert!(result.is_err(), "panic must report FileSaved Err");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(
            lock_or_recover(&media.busy).is_empty(),
            "Media::busy must clear before FileSaved failure arrives"
        );
    }
}
