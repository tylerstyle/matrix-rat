//! Browser file I/O (docs/WEB-PHASE-2.md §4): the hidden `<input type="file">` picker,
//! bounded sequential reading of picked/pasted/dropped `File` objects into `App::on_files`,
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
    Instant, Picked, PickedFile, Source, sleep_until, small_version_box,
};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    ClipboardEvent, DataTransfer, DragEvent, File, FileList, HtmlAnchorElement, HtmlInputElement,
    Url,
};

use crate::audio_dom::blob_from_bytes;
use crate::dom;
use crate::files::{self, PendingDownloadUrls, SizeDecision};
use crate::shell::{Shell, Work};
use crate::{picture_small_dom, video_poster, video_poster_dom};

/// Owns the hidden `<input id="file-picker">` and serializes async file-reading batches so
/// overlapping drops/pastes read one `File` at a time and never hold `RefCell` borrows
/// across `.await`.
pub(crate) struct Files {
    picker: HtmlInputElement,
    pending: RefCell<VecDeque<Vec<File>>>,
    reading: Cell<bool>,
}

impl Files {
    /// Looks up the hidden `<input id="file-picker" type="file">` attached in `index.html`.
    pub(crate) fn new() -> Result<Self, &'static str> {
        let picker = dom::element("file-picker")
            .and_then(|element| element.dyn_into::<HtmlInputElement>().ok())
            .ok_or("no #file-picker")?;
        Ok(Self {
            picker,
            pending: RefCell::new(VecDeque::new()),
            reading: Cell::new(false),
        })
    }

    pub(crate) fn picker(&self) -> &HtmlInputElement {
        &self.picker
    }

    /// Opens the browser's file picker inside the current user gesture.
    pub(crate) fn pick(&self, images_only: bool, multiple: bool) {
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
    /// event) to be read sequentially and delivered to `App::on_files`.
    pub(crate) fn enqueue(&self, shell: &Rc<Shell>, batch: Vec<File>) {
        if batch.is_empty() || shell.stopped() {
            return;
        }
        self.pending.borrow_mut().push_back(batch);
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
                shell.files().pending.borrow_mut().clear();
                shell.files().reading.set(false);
                return;
            }
            let next = shell.files().pending.borrow_mut().pop_front();
            if next.is_none() {
                shell.files().reading.set(false);
            }
            next
        };
        let Some(batch) = next else {
            return;
        };
        let picked = read_batch(weak, batch).await;
        if picked.is_empty() {
            continue;
        }
        let Some(shell) = weak.upgrade() else {
            return;
        };
        if shell.stopped() {
            shell.files().pending.borrow_mut().clear();
            shell.files().reading.set(false);
            return;
        }
        shell.run(Work::Files(picked));
    }
}

/// Reads one batch of `File` handles sequentially, checking size against what the app
/// sends of one file (`App::send_limit`: 100 MiB, or the server's limit where that is
/// smaller) BEFORE calling `arrayBuffer()` and re-checking the returned buffer length
/// before copying into WASM memory. A file larger than `BIG_FILE` (20 MB) is not
/// read at all: the page holds it, and the app reads it in slices as it sends it.
async fn read_batch(weak: &Weak<Shell>, batch: Vec<File>) -> Vec<Picked> {
    let mut picked = Vec::with_capacity(batch.len());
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
            SizeDecision::Read(size) if !files::read_whole(size) => {
                let video = if video_poster::is_video_candidate(&mime, &name) {
                    video_poster_dom::extract(&file).await
                } else {
                    None
                };
                if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                    return Vec::new();
                }
                let held = PickedFile::new(file, name, mime, size, video);
                picked.push(Picked::Read(Source::Picked(held)));
            }
            SizeDecision::Read(_) => {
                // A video's poster first: while a `<video>` and its canvases decode it,
                // the file is not held in wasm memory as well.
                let is_video = video_poster::is_video_candidate(&mime, &name);
                let video = if is_video {
                    video_poster_dom::extract(&file).await
                } else {
                    None
                };
                if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                    return Vec::new();
                }
                match JsFuture::from(file.array_buffer()).await {
                    Ok(buffer) => {
                        if weak.upgrade().is_none_or(|shell| shell.stopped()) {
                            return Vec::new();
                        }
                        let array = Uint8Array::new(&buffer);
                        let actual_len = u64::from(array.byte_length());
                        if files::exceeds_limit(actual_len, limit) {
                            picked.push(Picked::TooLarge {
                                name,
                                size: actual_len,
                            });
                        } else {
                            let data = to_shared(&array);
                            // The JS copy is not kept while a picture's small version is
                            // made.
                            drop(array);
                            drop(buffer);
                            // A large picture's small version, made by the browser from
                            // the file: no picture is decoded in wasm memory to send it.
                            let wanted = (!is_video).then(|| small_version_box(&data)).flatten();
                            let small = match wanted {
                                Some(wanted) => {
                                    picture_small_dom::extract(&file, wanted, data.len()).await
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
        shell.files().enqueue(shell, batch);
    }
}

/// Handles `cancel` on `#file-picker`: resets `value` and leaves the app untouched.
pub(crate) fn on_picker_cancel(shell: &Rc<Shell>) {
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
    shell.files().enqueue(shell, batch);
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
        shell.files().enqueue(shell, batch);
    }
}

thread_local! {
    static PENDING_DOWNLOADS: RefCell<PendingDownloadUrls<String>> =
        RefCell::new(PendingDownloadUrls::default());
}

/// Revokes every pending download `blob:` URL immediately (called on logout and shell stop).
pub(crate) fn revoke_pending_downloads() {
    let urls = PENDING_DOWNLOADS.with(|slot| slot.borrow_mut().drain_all());
    for url in urls {
        let _ = Url::revoke_object_url(&url);
    }
}

/// Triggers a browser download (`OsRequest::Download`) using a `Blob`, an object URL and a
/// temporary `<a download>` element, revoking the URL after [`files::REVOKE_DELAY`] (or
/// earlier if more than [`files::MAX_PENDING_DOWNLOAD_URLS`] downloads overlap).
pub(crate) fn download(name: &str, mime: &str, bytes: &[u8]) {
    let mime = files::download_mime(mime);
    let Some(blob) = blob_from_bytes(bytes, mime) else {
        dom::log_kind("a download could not be started");
        return;
    };
    download_blob(name, &blob);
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
    let (id, evicted) = PENDING_DOWNLOADS.with(|slot| slot.borrow_mut().push(url));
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
