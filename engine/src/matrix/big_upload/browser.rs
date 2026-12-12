//! A big file's slices in the browser: read from the page's `File`, gathered in a `Blob`
//! (which the browser keeps outside the app's memory, on its disk if it likes), and
//! uploaded with XMLHttpRequest. Not with `fetch`: it tells nothing of how far an upload
//! is, and Safari and Firefox cannot stream a request's body anyway, so the body would
//! be a `Blob` all the same.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use js_sys::{Array, JsString, Uint8Array};
use matrix_sdk::Client;
use matrix_sdk::ruma::OwnedMxcUri;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, File, ProgressEvent, XmlHttpRequest, XmlHttpRequestUpload};
use zeroize::Zeroizing;

use super::{Io, MAX_ANSWER, UploadError, answer, upload_url};
use crate::files::PickedFile;
use crate::rt;
use crate::time::Instant;

/// How often a running upload is looked at (and the app told how far it is).
const POLL: Duration = Duration::from_millis(250);
/// How long an upload may stand still before it is given up: the network is gone.
const STALL: Duration = Duration::from_secs(60);
/// How long the server may take to answer once it has all of the file: it stores it
/// first.
const ANSWER_WAIT: Duration = Duration::from_secs(180);

/// The browser's file, and what goes out of it.
pub(super) struct BrowserIo {
    file: File,
    /// What goes out, in order: a `Blob` for each encrypted slice, or parts of the file
    /// itself.
    parts: Array,
}

impl BrowserIo {
    pub(super) fn new(picked: &PickedFile) -> Result<Self, String> {
        let file = picked
            .file()
            .ok_or_else(|| "the file is no longer there".to_owned())?;
        Ok(Self {
            file,
            parts: Array::new(),
        })
    }
}

impl Io for BrowserIo {
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
        let unread = |_| "the browser could not read it".to_owned();
        let end = at + len as u64;
        let slice = self
            .file
            .slice_with_f64_and_f64(at as f64, end as f64)
            .map_err(unread)?;
        let buffer = JsFuture::from(slice.array_buffer()).await.map_err(unread)?;
        let bytes = Uint8Array::new(&buffer);
        if bytes.length() as usize != len {
            return Err("it is shorter than it was".to_owned());
        }
        into.clear();
        into.resize(len, 0);
        bytes.copy_to(into);
        Ok(())
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
        // Copied out of the app's memory at once: its buffer takes the next slice.
        let copy = Uint8Array::from(bytes);
        let part = Blob::new_with_u8_array_sequence(&Array::of1(&copy))
            .map_err(|_| "the browser could not keep it".to_owned())?;
        self.parts.push(&part);
        Ok(())
    }

    fn keep_rest(&mut self, at: u64) -> Result<(), String> {
        let rest: Blob = if at == 0 {
            self.file.clone().into()
        } else {
            self.file
                .slice_with_f64(at as f64)
                .map_err(|_| "the browser could not read it".to_owned())?
        };
        self.parts.push(&rest);
        Ok(())
    }

    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError> {
        let failed = |why: &str| UploadError::Failed(why.to_owned());
        let options = BlobPropertyBag::new();
        options.set_type(content_type);
        let body = Blob::new_with_blob_sequence_and_options(&self.parts, &options)
            .map_err(|_| failed("the browser could not put it together"))?;
        let url = upload_url(&client.homeserver())
            .ok_or_else(|| failed("the server's address takes no upload"))?;
        // Asked for each try: the session may have been renewed since.
        let token = Zeroizing::new(client.access_token().ok_or(UploadError::Unauthorized)?);
        post(url.as_str(), &token, content_type, &body, progress).await
    }
}

/// Uploads `body` to `url` as `content_type` with the session's `token`, telling
/// `progress` how far it is; or why not. Given up when it stands still for [`STALL`]
/// (for [`ANSWER_WAIT`] once the server has all of it). Dropped before it ends (a
/// cancel), the upload stops.
async fn post(
    url: &str,
    token: &str,
    content_type: &str,
    body: &Blob,
    mut progress: impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, UploadError> {
    let refused = |_| UploadError::Failed("the browser could not start the upload".to_owned());
    let request = XmlHttpRequest::new().map_err(refused)?;
    request
        .open_with_async("POST", url, true)
        .map_err(refused)?;
    let authorization = Zeroizing::new(format!("Bearer {token}"));
    request
        .set_request_header("Authorization", &authorization)
        .map_err(refused)?;
    request
        .set_request_header("Content-Type", content_type)
        .map_err(refused)?;
    let sent = Rc::new(Cell::new(0.0_f64));
    let ended = Rc::new(Cell::new(false));
    let on_progress = {
        let sent = Rc::clone(&sent);
        Closure::<dyn FnMut(ProgressEvent)>::new(move |event: ProgressEvent| {
            sent.set(event.loaded());
        })
    };
    let on_end = {
        let ended = Rc::clone(&ended);
        Closure::<dyn FnMut()>::new(move || ended.set(true))
    };
    let upload = request.upload().map_err(refused)?;
    upload.set_onprogress(Some(on_progress.as_ref().unchecked_ref()));
    request.set_onloadend(Some(on_end.as_ref().unchecked_ref()));
    let running = Running {
        request: request.clone(),
        upload,
        ended: Rc::clone(&ended),
        _handlers: (on_progress, on_end),
    };
    request.send_with_opt_blob(Some(body)).map_err(refused)?;
    let total = body.size() as u64;
    progress(0, total);
    let (mut last, mut since) = (0, Instant::now());
    while !ended.get() {
        rt::sleep(POLL).await;
        let now = (sent.get() as u64).min(total);
        if now != last {
            (last, since) = (now, Instant::now());
            progress(now, total);
            continue;
        }
        let wait = if now >= total { ANSWER_WAIT } else { STALL };
        if since.elapsed() > wait {
            // `running` goes, and stops the upload.
            return Err(UploadError::Failed(
                "the upload stood still: the server stopped answering".to_owned(),
            ));
        }
    }
    drop(running);
    progress(total, total);
    let status = request.status().unwrap_or(0);
    // Bounded before it is copied into the app's memory.
    let text = js_sys::Reflect::get(&request, &"responseText".into())
        .ok()
        .and_then(|text| text.dyn_into::<JsString>().ok());
    let text = match text {
        Some(text) if text.length() as usize <= MAX_ANSWER => String::from(text),
        Some(_) => {
            return Err(UploadError::Failed(
                "the server's answer was not understood".to_owned(),
            ));
        }
        None => String::new(),
    };
    answer(status, &text)
}

/// An upload going on: stopped if this is dropped before it ends (a cancel drops it
/// with its task), and its handlers taken off.
struct Running {
    request: XmlHttpRequest,
    upload: XmlHttpRequestUpload,
    ended: Rc<Cell<bool>>,
    /// Called by the browser while the upload goes on: they live as long.
    _handlers: Handlers,
}

/// What the browser calls as an upload goes (bytes sent so far) and when it ends.
type Handlers = (Closure<dyn FnMut(ProgressEvent)>, Closure<dyn FnMut()>);

impl Drop for Running {
    fn drop(&mut self) {
        self.upload.set_onprogress(None);
        self.request.set_onloadend(None);
        if !self.ended.get() {
            let _ = self.request.abort();
        }
    }
}
