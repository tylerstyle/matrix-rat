//! One download from the homeserver, natively by `reqwest` and in the browser by `fetch`: the
//! address of a file or its thumbnail, a body that is read no further than its limit, and when a
//! download that brings nothing more is given up. Why one failed is [`Refused`].
//!
//! A body that breaks off is an error of `reqwest`'s and `fetch`'s, as far as the answer says where
//! it ends: by `Content-Length`, or by its last chunk. Two are not told from a whole one: an answer
//! with neither, whose connection is closed too early; and in Firefox a compressed one that has
//! fewer bytes than its `Content-Length`. What was read is not compared with `Content-Length`
//! here: that counts the bytes as they were sent, and the ones read are unpacked, so a compressed
//! picture that is whole would have fewer. Whether an answer without content will do is for the
//! caller to say (`Wanted` in `source`).

use std::time::Duration;

use matrix_sdk::Client;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::reqwest::{self, StatusCode};
use matrix_sdk::ruma::MxcUri;
use url::Url;

use super::FAILED;
#[cfg(test)]
use super::IDLE;
use super::budget::BUSY_DOWNLOAD;
#[cfg(not(target_family = "wasm"))]
use super::save::SAVE_CEILING;
use super::source::is_verified_media_cache_uri;
use crate::images::{MAX_DOWNLOAD, human_size_down, human_size_up};
use crate::rt;

/// What a download may take in all at the HTTP layer: no less than the longest time that
/// any kind of download has ([`SAVE_CEILING`]), so that the caller's own budget is what
/// ends a slow download. Without it the client's 30 s for API requests applied to the
/// whole body, and a 20 MB picture below about 5 Mbit/s failed every time, Retry
/// included. The browser's `fetch` has no such limit.
#[cfg(not(target_family = "wasm"))]
const TRANSFER_CEILING: Duration = SAVE_CEILING;

/// What counts as progress: this much since the last time it was counted. A server that
/// sends a byte now and then, or empty pieces, holds a download no longer than one that
/// sends nothing; any real connection, however slow, brings this much in [`IDLE`](super::IDLE).
const PROGRESS: u64 = 4 * 1024;

/// Buffer capacity past which [`grow_bounded`] switches from doubling to fixed linear
/// steps (`+LINEAR_GROW_STEP`). Rust's wasm `dlmalloc` has no `remap`, so growing still
/// allocates, copies, and frees, but linear steps cut fragmentation and worst-case peak
/// compared to doubling when `Content-Length` is absent; declared-size pre-reservation
/// (`size_hint`) is the primary 1× protection.
const LINEAR_GROW_THRESHOLD: usize = 16 * 1024 * 1024;

const LINEAR_GROW_STEP: usize = 8 * 1024 * 1024;

/// When a download that is still coming is given up: [`IDLE`](super::IDLE) (or a test's own) after
/// it last made progress, which is [`PROGRESS`] bytes since the time before.
pub(super) struct Progress {
    idle: Duration,
    deadline: crate::time::Instant,
    since: u64,
}

impl Progress {
    pub(super) fn new(idle: Duration) -> Self {
        Self {
            idle,
            deadline: crate::time::Instant::now() + idle,
            since: 0,
        }
    }

    /// `bytes` more came, at `now`.
    pub(super) fn came(&mut self, bytes: usize, now: crate::time::Instant) {
        self.since = self.since.saturating_add(bytes as u64);
        if self.since >= PROGRESS {
            self.since = 0;
            self.deadline = now + self.idle;
        }
    }

    /// What the bytes went to held the download up for `waited` (a slow disk, the
    /// decryption in the browser): that is not the network's idling, and puts the end off
    /// by as much.
    pub(super) fn held(&mut self, waited: Duration) {
        self.deadline = self.deadline.checked_add(waited).unwrap_or(self.deadline);
    }

    pub(super) fn deadline(&self) -> crate::time::Instant {
        self.deadline
    }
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
    /// Waiting on the shared browser download byte budget took too long.
    Busy,
    Failed,
}

impl Refused {
    pub(super) fn reason(&self) -> String {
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

/// [`bounded_get_idle`] with [`IDLE`](super::IDLE).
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

/// Reads the body of `url` into memory, but never more than `limit` bytes: a larger
/// `Content-Length` is refused before the body is read, and a body that turns out
/// longer is dropped as soon as it passes the limit. `Ok(None)`: the server does not
/// know this address (an older server without authenticated media). Given up after
/// `idle` without a byte; what it may take in all is the caller's budget. (The app
/// reaches it through [`get_within`](super::get_within), which says how long a download may stall.)
#[cfg(not(target_family = "wasm"))]
pub(super) async fn bounded_get_idle(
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
pub(super) fn download_failed(err: reqwest::Error) -> Refused {
    tracing::debug!(why = %crate::logsafe::kind(&err), "could not download media");
    Refused::Failed
}

/// The answer to a download of `url`, its body not read yet: refused if it says it is
/// longer than `limit`, `Ok(None)` if the server does not know the address (see
/// [`bounded_get_idle`]), given up after `idle` without an answer.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn open_get(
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

/// A download that went [`IDLE`](super::IDLE) without progress.
pub(super) fn stalled() -> Refused {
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
pub(super) async fn bounded_get_idle(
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
pub(super) struct Answer {
    pub(super) response: web_sys::Response,
    /// What the server says of the body's length.
    length: Option<u64>,
    transfer: AbortOnDrop,
}

#[cfg(target_family = "wasm")]
impl Answer {
    /// The body was read to its end: nothing is left to abort.
    pub(super) fn all_came(&mut self) {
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
pub(super) async fn open_get(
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
pub(super) enum Body {
    /// There is none.
    Empty,
    /// Its pieces, as they come.
    Stream(BodyStream),
    /// A `Response` without a `ReadableStream` reader: only the whole at once.
    Whole,
}

#[cfg(target_family = "wasm")]
impl Body {
    pub(super) fn of(response: &web_sys::Response) -> Self {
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
pub(super) struct BodyStream {
    reader: wasm_bindgen::JsValue,
    read: js_sys::Function,
}

#[cfg(target_family = "wasm")]
impl BodyStream {
    /// The next piece, `None` after the last one. One that does not come by `deadline`
    /// ends the stream: the download stalled.
    pub(super) async fn next(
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
    pub(super) fn cancel(&self) {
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
pub(super) async fn whole_body(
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
pub(super) fn media_url(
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
pub(super) struct Thumb {
    pub(super) width: u32,
    pub(super) height: u32,
    /// Cut to exactly this shape instead of fitting inside it.
    pub(super) crop: bool,
}

impl Thumb {
    pub(super) fn scale((width, height): (u32, u32)) -> Self {
        Self {
            width,
            height,
            crop: false,
        }
    }

    pub(super) fn crop((width, height): (u32, u32)) -> Self {
        Self {
            width,
            height,
            crop: true,
        }
    }
}

#[cfg(test)]
mod tests;
