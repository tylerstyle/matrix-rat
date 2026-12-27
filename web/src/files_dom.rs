//! Browser file I/O (docs/developers/WEB-PHASE-2.md §4): the hidden `<input type="file">` picker,
//! bounded sequential reading of picked/pasted/dropped `File` objects into
//! `App::on_files_for`,
//! and `Blob` + `<a download>` downloads with delayed object-URL revocation.
//!
//! Privacy: file names, contents, MIME types, sizes and raw browser error messages never
//! go to the console — only static kind descriptions through `dom::log_kind`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use js_sys::Uint8Array;
use matrix_rat_engine::engine::{
    BrowserThumbnail, Content, FilePlace, Instant, Picked, PickedFile, Source,
    let_go_of_held_downloads, probe_small_version_box, sleep_until, small_version_box,
};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    ClipboardEvent, DataTransfer, DragEvent, File, FileList, HtmlAnchorElement, HtmlInputElement,
    Url,
};

use crate::audio_dom::blob_from_bytes;
use crate::dom;
use crate::files::{
    self, BatchMemoryBudget, HeaderProbe, PendingDownloadUrls, ReadingCounter, SizeDecision,
};
use crate::shell::{Shell, Work};
use crate::{picture_small_dom, video_poster, video_poster_dom};

/// Owns the hidden `<input id="file-picker">` and serializes async file-reading batches so
/// overlapping drops/pastes read one `File` at a time and never hold `RefCell` borrows
/// across `.await`.
pub(crate) struct Files {
    picker: HtmlInputElement,
    /// Where the files go that the open picker is for.
    picking: RefCell<Option<FilePlace>>,
    pending: RefCell<VecDeque<(FilePlace, Vec<File>, u64)>>,
    reading: Cell<bool>,
    counter: Cell<ReadingCounter>,
}

impl Files {
    /// Looks up the hidden `<input id="file-picker" type="file">` attached in `index.html`.
    pub(crate) fn new() -> Result<Self, &'static str> {
        let picker = dom::element("file-picker")
            .and_then(|element| element.dyn_into::<HtmlInputElement>().ok())
            .ok_or("no #file-picker")?;
        Ok(Self {
            picker,
            picking: RefCell::new(None),
            pending: RefCell::new(VecDeque::new()),
            reading: Cell::new(false),
            counter: Cell::new(ReadingCounter::default()),
        })
    }

    fn add_remaining(&self, count: usize) -> (u64, usize) {
        let mut counter = self.counter.get();
        let res = counter.add(count);
        self.counter.set(counter);
        res
    }

    fn sub_remaining(&self, shell: &Rc<Shell>, generation: u64, count: usize) {
        let mut counter = self.counter.get();
        let changed = counter.sub(generation, count);
        self.counter.set(counter);
        if let Some(next) = changed
            && !shell.stopped()
        {
            shell.run(Work::ReadingFiles(next));
        }
    }

    pub(crate) fn clear_pending(&self) {
        self.picking.take();
        self.pending.borrow_mut().clear();
        let mut counter = self.counter.get();
        counter.clear();
        self.counter.set(counter);
    }

    fn clear_remaining(&self, shell: &Rc<Shell>) {
        self.clear_pending();
        self.reading.set(false);
        if !shell.stopped() {
            shell.run(Work::ReadingFiles(0));
        }
    }

    pub(crate) fn picker(&self) -> &HtmlInputElement {
        &self.picker
    }

    /// Opens the browser's file picker inside the current user gesture, for files that go
    /// to `place`.
    pub(crate) fn pick(&self, images_only: bool, multiple: bool, place: Option<FilePlace>) {
        self.picking.replace(place);
        let attrs = files::picker_attrs(images_only, multiple);
        // Clearing `value` before opening ensures selecting the exact same file twice in a
        // row still fires `change`.
        self.picker.set_value("");
        self.picker.set_multiple(attrs.multiple);
        match attrs.accept {
            Some(accept) => {
                let _ = self.picker.set_attribute("accept", accept);
            }
            None => {
                let _ = self.picker.remove_attribute("accept");
            }
        }
        self.picker.click();
    }

    /// Queues a batch of `File` handles (already snapshotted synchronously from a DOM
    /// event) to be read sequentially and delivered to `App::on_files_for`: they go to
    /// `place`, or without one to what is open now. Reading may take the browser seconds.
    fn enqueue(&self, shell: &Rc<Shell>, batch: Vec<File>, place: Option<FilePlace>) {
        if batch.is_empty() || shell.stopped() {
            return;
        }
        let Some(place) = place.or_else(|| shell.file_place()) else {
            dom::log_kind("files came while the app was busy");
            return;
        };
        if !place.takes_files() {
            return;
        }
        let count = batch.len();
        let (generation, next) = self.add_remaining(count);
        self.pending
            .borrow_mut()
            .push_back((place, batch, generation));
        if !shell.stopped() {
            shell.run(Work::ReadingFiles(next));
        }
        if self.reading.replace(true) {
            return;
        }
        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            drain_batches(&weak).await;
        });
    }
}

/// Drains queued file batches one by one without holding any `RefCell` borrow across an
/// `.await`.
async fn drain_batches(weak: &Weak<Shell>) {
    loop {
        let next = {
            let Some(shell) = weak.upgrade() else {
                return;
            };
            if shell.stopped() {
                shell.files().clear_remaining(&shell);
                return;
            }
            let next = shell.files().pending.borrow_mut().pop_front();
            if next.is_none() {
                shell.files().reading.set(false);
                let mut counter = shell.files().counter.get();
                let reset = counter.finish_idle();
                shell.files().counter.set(counter);
                if let Some(0) = reset {
                    shell.run(Work::ReadingFiles(0));
                }
            }
            next
        };
        let Some((place, batch, generation)) = next else {
            return;
        };
        let picked = read_batch(weak, batch, place.is_avatar(), generation).await;
        if picked.is_empty() {
            continue;
        }
        let Some(shell) = weak.upgrade() else {
            return;
        };
        if shell.stopped() {
            shell.files().clear_remaining(&shell);
            return;
        }
        shell.run(Work::Files(place, picked));
    }
}

/// Reads only the leading [`files::IMAGE_HEADER_SLICE_BYTES`] prefix of `file` to parse
/// image dimensions and extract a browser-made small version *before* reading the full
/// file into wasm memory (avoiding overlapping wasm bytes with canvas/bitmap decode, and
/// preserving thumbnails for `<= BIG_FILE` photos that spill over to `Source::Picked`).
///
/// Returns `(thumbnail, HeaderProbe)` so a decode failure/timeout after finding the
/// header never retries again with the full file resident in wasm memory (`H3-7`).
async fn extract_image_small(file: &File, size: u64) -> (Option<BrowserThumbnail>, HeaderProbe) {
    let head_len = size.min(files::IMAGE_HEADER_SLICE_BYTES);
    if head_len == 0 {
        return (None, HeaderProbe::Resolved);
    }
    let Ok(orig_len) = usize::try_from(size) else {
        return (None, HeaderProbe::Resolved);
    };
    let Ok(slice) = file.slice_with_f64_and_f64(0.0, head_len as f64) else {
        return (None, HeaderProbe::Resolved);
    };
    let Ok(buf) = JsFuture::from(slice.array_buffer()).await else {
        return (None, HeaderProbe::Resolved);
    };
    let head = Uint8Array::new(&buf).to_vec();
    drop(buf);
    let (wanted, probe) = files::classify_header_probe(probe_small_version_box(&head, size));
    drop(head);
    match wanted {
        Some(wanted) => (
            picture_small_dom::extract(file, wanted, orig_len).await,
            probe,
        ),
        None => (None, probe),
    }
}

/// Decrements the active reading count as each file in a batch completes (or on early
/// exit), guarded by `generation` so a stale batch after logout cannot affect a new one.
struct BatchRemainingGuard<'a> {
    weak: &'a Weak<Shell>,
    generation: u64,
    left: usize,
}

impl BatchRemainingGuard<'_> {
    fn done_one(&mut self) {
        if self.left == 0 {
            return;
        }
        self.left -= 1;
        if let Some(shell) = self.weak.upgrade() {
            shell.files().sub_remaining(&shell, self.generation, 1);
        }
    }
}

impl Drop for BatchRemainingGuard<'_> {
    fn drop(&mut self) {
        if self.left == 0 {
            return;
        }
        let left = self.left;
        self.left = 0;
        if let Some(shell) = self.weak.upgrade() {
            shell.files().sub_remaining(&shell, self.generation, left);
        }
    }
}

/// Reads one batch of `File` handles sequentially, checking size against what the app
/// sends of one file (`App::send_limit`: 100 MiB, or the server's limit where that is
/// smaller) BEFORE calling `arrayBuffer()` and re-checking the returned buffer length
/// before copying into WASM memory. A file larger than `BIG_FILE` (20 MB), or one that
/// would push cumulative in-memory attachments past [`files::MAX_WHOLE_BATCH_BYTES`], is
/// kept as `Source::Picked` and read in 2 MiB slices as it is sent. A single picture for an
/// avatar field (`for_avatar`) is read whole.
async fn read_batch(
    weak: &Weak<Shell>,
    batch: Vec<File>,
    for_avatar: bool,
    generation: u64,
) -> Vec<Picked> {
    let mut remaining = BatchRemainingGuard {
        weak,
        generation,
        left: batch.len(),
    };
    let Some(existing_bytes) = weak
        .upgrade()
        .filter(|shell| !shell.stopped())
        .map(|shell| shell.pending_browser_bytes())
    else {
        return Vec::new();
    };
    let batch_len = batch.len();
    let mut budget = BatchMemoryBudget::new(existing_bytes, batch_len);
    let mut picked = Vec::with_capacity(batch_len);
    for file in batch {
        let Some(limit) = weak
            .upgrade()
            .filter(|shell| !shell.stopped())
            .map(|shell| shell.send_limit())
        else {
            return Vec::new();
        };
        let mime = file.type_();
        let name = files::file_name(&file.name(), &mime);
        match files::check_size(file.size(), limit) {
            SizeDecision::TooLarge(size) => {
                // Larger than the app sends: never call `arrayBuffer()`.
                picked.push(Picked::TooLarge { name, size });
            }
            SizeDecision::Invalid => {
                dom::log_kind("a chosen file had an invalid size");
                // `size: 0` tells `App::on_files` the file could not be read without
                // calling `arrayBuffer()`.
                picked.push(Picked::TooLarge { name, size: 0 });
            }
            SizeDecision::Read(size) => {
                // Avatar fields accept at most one picture (`App::on_files` refuses
                // multi-file batches outright): never extract thumbnails or read any file
                // whole into wasm memory for a multi-file avatar drop/paste (`uploads N2`).
                if for_avatar && batch_len > 1 {
                    let held = PickedFile::new(file, name, mime, size, None, None);
                    picked.push(Picked::Read(Source::Picked(held)));
                    remaining.done_one();
                    continue;
                }
                // Extract video poster or pre-read image thumbnail *before* calling
                // `arrayBuffer()` so the full file is never resident in wasm while
                // browser decoders / canvases run.
                let is_video = video_poster::is_video_candidate(&mime, &name);
                let video = if is_video {
                    video_poster_dom::extract(&file).await
                } else {
                    None
                };
                if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                    return Vec::new();
                }
                let (small, header_probe) = if !is_video && files::read_whole(size) {
                    extract_image_small(&file, size).await
                } else {
                    (None, HeaderProbe::Resolved)
                };
                // Re-check live pending bytes right before `arrayBuffer()` so a concurrent
                // voice note spills cleanly instead of exceeding
                // `BROWSER_MAX_PENDING_BYTES` (`H3-4`).
                let Some(live_existing) = weak
                    .upgrade()
                    .filter(|shell| !shell.stopped())
                    .map(|shell| shell.try_pending_browser_bytes())
                else {
                    return Vec::new();
                };
                if !files::resync_and_take_whole(&mut budget, live_existing, size, for_avatar) {
                    let held = PickedFile::new(file, name, mime, size, video, small);
                    picked.push(Picked::Read(Source::Picked(held)));
                    remaining.done_one();
                    continue;
                }
                match JsFuture::from(file.array_buffer()).await {
                    Ok(buffer) => {
                        if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                            return Vec::new();
                        }
                        let array = Uint8Array::new(&buffer);
                        let actual_len = u64::from(array.byte_length());
                        if files::exceeds_limit(actual_len, limit) {
                            budget.release_grown_spill(size);
                            picked.push(Picked::TooLarge {
                                name,
                                size: actual_len,
                            });
                        } else if !files::read_whole(actual_len) {
                            // The file grew past BIG_FILE between `file.size()` and read:
                            // spill to `PickedFile` without copying into wasm memory.
                            drop(array);
                            drop(buffer);
                            budget.release_grown_spill(size);
                            let held = PickedFile::new(file, name, mime, actual_len, video, small);
                            picked.push(Picked::Read(Source::Picked(held)));
                        } else {
                            let data = to_shared(&array);
                            // The JS copy is not kept after copying into wasm memory.
                            drop(array);
                            drop(buffer);
                            // Rare fallback only when the 256 KiB header slice did not
                            // reach the image header (never retrying a decode failure;
                            // `H3-7`).
                            let small = match small {
                                Some(thumb) => Some(thumb),
                                None if files::should_retry_image_small(
                                    header_probe,
                                    is_video,
                                    data.len() as u64,
                                ) =>
                                {
                                    match small_version_box(&data) {
                                        Some(wanted) => {
                                            picture_small_dom::extract(&file, wanted, data.len())
                                                .await
                                        }
                                        None => None,
                                    }
                                }
                                None => None,
                            };
                            if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                                return Vec::new();
                            }
                            picked.push(Picked::Read(Source::Bytes {
                                name,
                                mime,
                                data,
                                video,
                                small,
                            }));
                        }
                    }
                    Err(_) => {
                        dom::log_kind("a chosen file could not be read");
                        picked.push(Picked::TooLarge { name, size: 0 });
                    }
                }
            }
        }
        remaining.done_one();
    }
    picked
}

/// The bytes of `array`, copied once into wasm's memory: through a `Vec` they would be
/// copied twice (a `Vec` cannot become an `Arc<[u8]>` in place), and for a moment take
/// twice the file's size in a memory that never shrinks.
fn to_shared(array: &Uint8Array) -> Arc<[u8]> {
    // Collected from an iterator of known length: allocated once, at its size.
    let mut data: Arc<[u8]> = std::iter::repeat_n(0, array.length() as usize).collect();
    match Arc::get_mut(&mut data) {
        Some(slot) => {
            array.copy_to(slot);
            data
        }
        // Never: nothing else has it yet.
        None => array.to_vec().into(),
    }
}

/// Snapshots every `File` out of a `FileList`.
fn extract_file_list(list: &FileList) -> Vec<File> {
    (0..list.length())
        .filter_map(|index| list.get(index))
        .collect()
}

/// Snapshots files from a `DataTransfer` (clipboard or drop), falling back to
/// `DataTransferItemList` only when `files` is empty.
fn extract_transfer_files(data: &DataTransfer) -> Vec<File> {
    let from_list = data
        .files()
        .map(|list| extract_file_list(&list))
        .unwrap_or_default();
    if !from_list.is_empty() {
        return from_list;
    }
    let items = data.items();
    (0..items.length())
        .filter_map(|index| items.get(index))
        .filter(|item| item.kind() == "file")
        .filter_map(|item| item.get_as_file().ok().flatten())
        .collect()
}

/// Whether `data.types` advertises `"Files"`.
fn transfer_has_files(data: &DataTransfer) -> bool {
    data.types().iter().any(|kind| {
        kind.as_string()
            .is_some_and(|token| files::has_files_type([token.as_str()]))
    })
}

/// Handles `change` on `#file-picker`: snapshots chosen files, resets `value` and queues
/// them for bounded reading.
pub(crate) fn on_picker_change(shell: &Rc<Shell>) {
    let picker = shell.files().picker();
    let place = shell.files().picking.take();
    if shell.stopped() {
        picker.set_value("");
        return;
    }
    let batch = picker
        .files()
        .map(|list| extract_file_list(&list))
        .unwrap_or_default();
    picker.set_value("");
    if !batch.is_empty() {
        shell.files().enqueue(shell, batch, place);
    }
}

/// Handles `cancel` on `#file-picker`: resets `value` and leaves the app untouched.
pub(crate) fn on_picker_cancel(shell: &Rc<Shell>) {
    shell.files().picking.take();
    shell.files().picker().set_value("");
}

/// Handles `paste` when the clipboard carries files or pictures; returns `true` when files
/// were present and handled (calling `preventDefault`), `false` so text-only paste stays
/// untouched for step 13 / step 15.
pub(crate) fn paste_files(shell: &Rc<Shell>, event: &ClipboardEvent) -> bool {
    if shell.stopped() {
        return false;
    }
    let Some(data) = event.clipboard_data() else {
        return false;
    };
    let batch = extract_transfer_files(&data);
    if batch.is_empty() {
        return false;
    }
    event.prevent_default();
    shell.files().enqueue(shell, batch, None);
    true
}

/// Handles `dragenter` and `dragover` on the page: always prevents browser navigation
/// while the app runs (so dropping a link or URL never replaces the app), and sets
/// `dropEffect` to `"copy"` for files or `"none"` otherwise.
pub(crate) fn drag_over(shell: &Rc<Shell>, event: &DragEvent) {
    if shell.stopped() {
        return;
    }
    event.prevent_default();
    if let Some(data) = event.data_transfer() {
        data.set_drop_effect(files::drop_effect(transfer_has_files(&data)));
    }
}

/// Handles `drop` on the page: always prevents browser navigation while the app runs (so
/// dropping a link or URL never leaves the app); files go to the bounded reader and drops
/// without files are ignored (never pasted).
pub(crate) fn drop_files(shell: &Rc<Shell>, event: &DragEvent) {
    if shell.stopped() {
        return;
    }
    event.prevent_default();
    let Some(data) = event.data_transfer() else {
        return;
    };
    let batch = extract_transfer_files(&data);
    if !batch.is_empty() {
        shell.files().enqueue(shell, batch, None);
    }
}

thread_local! {
    static PENDING_DOWNLOADS: RefCell<PendingDownloadUrls<String>> =
        RefCell::new(PendingDownloadUrls::default());
}

/// Lets go of every downloaded file at once (called on logout and shell stop): those on
/// their way to a download or the player, and the `blob:` URLs of downloads that began.
pub(crate) fn let_go_of_downloads() {
    let_go_of_held_downloads();
    let urls = PENDING_DOWNLOADS.with(|slot| slot.borrow_mut().drain_all());
    for url in urls {
        let _ = Url::revoke_object_url(&url);
    }
}

/// A `Blob` of `content` with the type `mime`: made of its bytes, or of the one it is held
/// in, which is not copied for it. `None` if the browser refuses, or a held one was let
/// go of.
pub(crate) fn blob_of(content: Content, mime: &str) -> Option<web_sys::Blob> {
    match content {
        Content::Bytes(bytes) => blob_from_bytes(&bytes, mime),
        Content::Held(held) => held.blob(mime),
    }
}

/// Triggers a browser download (`OsRequest::Download`) using a `Blob`, an object URL and a
/// temporary `<a download>` element, revoking the URL after [`files::REVOKE_DELAY`] (or
/// earlier if more than [`files::MAX_PENDING_DOWNLOAD_URLS`] downloads overlap).
pub(crate) fn download(name: &str, mime: &str, content: Content) {
    start_download(name, blob_of(content, files::download_mime(mime)));
}

/// As [`download`], a text that is the caller's to wipe.
pub(crate) fn download_text(name: &str, text: &str) {
    start_download(name, blob_from_bytes(text.as_bytes(), "text/plain"));
}

fn start_download(name: &str, blob: Option<web_sys::Blob>) {
    match blob {
        Some(blob) => download_blob(name, &blob),
        None => dom::log_kind("a download could not be started"),
    }
}

/// Triggers a browser download from an existing `Blob` without copying its bytes, minting
/// a dedicated object URL that is revoked after [`files::REVOKE_DELAY`] (or earlier if
/// more than [`files::MAX_PENDING_DOWNLOAD_URLS`] downloads overlap) so closing a media
/// overlay immediately afterwards never cancels an in-flight browser save while keeping
/// concurrent download memory bounded.
pub(crate) fn download_blob(name: &str, blob: &web_sys::Blob) {
    let name = files::download_name(name);
    let Some(document) = dom::document() else {
        dom::log_kind("a download could not be started");
        return;
    };
    let Some(body) = document.body() else {
        dom::log_kind("a download could not be started");
        return;
    };
    let Ok(url) = Url::create_object_url_with_blob(blob) else {
        dom::log_kind("a download could not be started");
        return;
    };
    let anchor = document
        .create_element("a")
        .ok()
        .and_then(|element| element.dyn_into::<HtmlAnchorElement>().ok());
    let Some(anchor) = anchor else {
        let _ = Url::revoke_object_url(&url);
        dom::log_kind("a download could not be started");
        return;
    };
    anchor.set_href(&url);
    anchor.set_download(name);
    anchor.set_rel("noopener");
    let _ = anchor.set_attribute("hidden", "");
    if body.append_child(&anchor).is_err() {
        let _ = Url::revoke_object_url(&url);
        dom::log_kind("a download could not be started");
        return;
    }
    anchor.click();
    anchor.remove();
    let blob_size = blob.size().max(0.0) as u64;
    let max_bytes = files::max_pending_download_bytes(dom::coarse_pointer());
    let (id, evicted) = PENDING_DOWNLOADS.with(|slot| {
        let mut pending = slot.borrow_mut();
        pending.set_max_bytes(max_bytes);
        pending.push(url, blob_size)
    });
    for old in evicted {
        let _ = Url::revoke_object_url(&old);
    }
    // Revoke after `REVOKE_DELAY` (60 s) unless evicted early or cleared on logout/stop:
    // Chromium/Firefox/Safari read the blob URL asynchronously after `.click()`, and iOS
    // Safari shows a confirmation sheet before fetching it.
    wasm_bindgen_futures::spawn_local(async move {
        sleep_until(Instant::now() + files::REVOKE_DELAY).await;
        if let Some(url) = PENDING_DOWNLOADS.with(|slot| slot.borrow_mut().take(id)) {
            let _ = Url::revoke_object_url(&url);
        }
    });
}
