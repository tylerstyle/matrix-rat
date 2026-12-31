//! The pictures of the chat and the viewer: which previews are tried before the file itself, and
//! what is made of them, pixels in the terminal and checked files in the browser. Also those that
//! move. The small ones of rooms, people and custom emoji are in `small`.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::room::MediaSource;

use super::budget::{
    ByteBudget, NotHad, TimeoutBudget, budget_reservation, cache_copy_allowance, with_room,
};
use super::http::{Refused, Thumb};
use super::source::{Wanted, drawn, get_with_cache_hint};
use super::{FAILED, Media};
#[cfg(not(target_family = "wasm"))]
use crate::images::Decoded;
use crate::images::{
    self, BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, FULL_PIXELS, MAX_DOWNLOAD,
    THUMBNAIL_PIXELS,
};
#[cfg(not(target_family = "wasm"))]
use crate::locks::lock_or_recover;
use crate::matrix::MatrixEvent;
use crate::matrix::answer::Listener as _;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::answer::answer;
use crate::model::MediaRef;

pub(super) const TIMEOUT: Duration = Duration::from_secs(60);

/// Below this size the file itself is fetched instead of a thumbnail: it is needed for
/// the viewer anyway and saves the server the scaling.
const SMALL_FILE: u64 = 256 * 1024;

/// How much is read of a file that was said to be small before giving that up.
const SMALL_FILE_LIMIT: u64 = 1024 * 1024;

/// Budget reservation and transfer cap for un-sized thumbnail fetches (`ServerThumbnail` /
/// `SenderThumbnail`) before any fallback to the full picture.
const THUMBNAIL_BUDGET: u64 = 2 * 1024 * 1024;

impl Media {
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
}

impl Media {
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

/// Which smaller source (if any) [`before_the_file`] puts before the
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
pub(super) fn spawn_blocking_holding_slot<F, T>(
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
pub(super) async fn load(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    budget: Option<&ByteBudget>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Result<Decoded, String> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let DownloadedBytes { bytes, step } = download_for_budgeted(
        client,
        media,
        size,
        full,
        false,
        None,
        budget,
        &mut deadline,
    )
    .await?;
    let max = pixel_limit(false, full);
    let decode_deadline = deadline.wall_deadline();
    // Decoding is CPU work and must not hold up the async threads; it shares the single
    // picture deadline with the fetch steps and keeps the slot until
    // the blocking task exits.
    let decoded = deadline
        .run(spawn_blocking_holding_slot(slot, move || {
            images::decode_within(&bytes, max, decode_deadline)
        }))
        .await
        .map_err(|()| not_shown(NotHad::TookTooLong))?
        .map_err(|err| {
            tracing::warn!(why = %crate::logsafe::kind(&err), "image decoder crashed");
            FAILED.to_owned()
        })?;
    drawn(client, step.source, step.thumbnail, decoded).await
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

pub(super) struct DownloadedBytes<'a> {
    pub(super) bytes: Vec<u8>,
    /// The way they came.
    step: Step<'a>,
}

impl DownloadedBytes<'_> {
    /// Whether they are the picture's own file, and no preview of it.
    pub(super) fn is_from_full(&self) -> bool {
        self.step.from_full
    }
}

impl std::fmt::Debug for DownloadedBytes<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadedBytes")
            .field("bytes_len", &self.bytes.len())
            .field("from_full", &self.is_from_full())
            .finish()
    }
}

#[cfg(any(target_family = "wasm", test))]
#[cfg_attr(
    not(target_family = "wasm"),
    expect(dead_code, reason = "a native test looks at the size alone")
)]
struct BrowserImagePayload {
    bytes: Vec<u8>,
    mime: &'static str,
    original: (u32, u32),
    target: (u32, u32),
    moves: bool,
    from_full: bool,
}

#[cfg(any(target_family = "wasm", test))]
async fn load_browser(
    client: &Client,
    media: &MediaRef,
    size: Option<u64>,
    full: bool,
    max_pixels: Option<(u32, u32)>,
    budget: Option<&ByteBudget>,
) -> Result<BrowserImagePayload, String> {
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let DownloadedBytes { bytes, step } = download_for_budgeted(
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
    let checked = images::check_browser_bitmap_header(&bytes);
    let header = drawn(client, step.source, step.thumbnail, checked).await?;
    let moves = images::animation::may_move(&bytes);
    let ceiling = max_pixels.unwrap_or_else(|| images::browser_bitmap_target(full));
    let target = images::fit_within(header.oriented_dimensions, ceiling);
    Ok(BrowserImagePayload {
        bytes,
        mime: header.mime,
        original: header.oriented_dimensions,
        target,
        moves,
        from_full: step.from_full,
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
    let checked = images::check_browser_bitmap_header(&bytes);
    let header = drawn(client, step.source, step.thumbnail, checked)
        .await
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

/// Computes `(reserve, limit)` for a server-generated thumbnail fetch.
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

/// Computes `(reserve, limit)` for a sender-provided thumbnail fetch.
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
        let (source, wanted) = (self.source, Wanted::Picture(self.declared));
        let work = get_with_cache_hint(client, source, self.thumbnail, self.limit, wanted, true);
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
pub(super) async fn download_for_budgeted<'a>(
    client: &Client,
    media: &'a MediaRef,
    size: Option<u64>,
    full: bool,
    browser: bool,
    browser_target: Option<(u32, u32)>,
    budget: Option<&ByteBudget>,
    deadline: &mut TimeoutBudget,
) -> Result<DownloadedBytes<'a>, String> {
    let budgeted = budget.is_some();
    for step in before_the_file(media, size, full, browser, browser_target, budgeted) {
        match step.get(client, budget, deadline).await {
            Ok(bytes) => return Ok(DownloadedBytes { bytes, step }),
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
        Ok(bytes) => Ok(DownloadedBytes { bytes, step }),
        Err(not) => Err(not_shown(not.classified(size, step.limit, MAX_DOWNLOAD))),
    }
}

#[cfg(test)]
mod tests;
