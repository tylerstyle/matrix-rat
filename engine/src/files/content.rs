//! What a download brought, on its way from the worker to the page: its bytes
//! ([`Content::Bytes`]), or a file that lies outside the app's memory, in a `Blob` of the
//! browser ([`Content::Held`]).
//!
//! The browser's memory for the app only ever grows: a video of 100 MB that lay in it once
//! kept them until the page was closed. So a file from the server goes through it in
//! pieces (`matrix::media::pieces`) and is held by the page's own objects, which stay on
//! the page's thread; the app's types only name it, by a number ([`HeldDownload`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::matrix::Checked;

/// A file outside the app's memory: in the browser a `Blob`, without a type.
#[cfg(target_family = "wasm")]
pub(crate) type OutsideFile = web_sys::Blob;
/// Natively the bytes themselves: only tests download as the browser does there.
#[cfg(not(target_family = "wasm"))]
pub(crate) type OutsideFile = Arc<[u8]>;

/// How many of a held file's first bytes stay at hand: as many as
/// [`crate::video::Format::sniff`] looks at.
pub(crate) const HEAD: usize = 64;

/// The content of a downloaded file.
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    /// Its bytes: a file the app made itself (an archive), or one from the SDK's store.
    Bytes(Vec<u8>),
    /// Outside the app's memory: a file that came from the server.
    Held(HeldDownload),
}

impl Content {
    pub fn size(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::Held(held) => held.size(),
        }
    }

    /// Its first bytes, at most [`HEAD`]: what tells one kind of video from another.
    pub(crate) fn head(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => &bytes[..bytes.len().min(HEAD)],
            Self::Held(held) => &held.0.head,
        }
    }

    /// All of it.
    #[cfg(test)]
    pub(crate) fn to_vec(&self) -> Vec<u8> {
        match self {
            Self::Bytes(bytes) => bytes.clone(),
            Self::Held(held) => access(|registry| registry.get(held.0.id))
                .map(|bytes| bytes.to_vec())
                .expect("let go of"),
        }
    }
}

impl From<Vec<u8>> for Content {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

/// Hand-written: the bytes are the user's. Their number only.
impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "Bytes({} bytes)", bytes.len()),
            Self::Held(held) => held.fmt(f),
        }
    }
}

/// A downloaded file that lies outside the app's memory. Made only of one that came whole
/// and, if it was encrypted, whose check sum fitted ([`Checked`]). Clones are the same
/// file; it is let go of when the last one goes, or with the login
/// ([`let_go_of_held_downloads`]).
#[derive(Clone)]
pub struct HeldDownload(Arc<Held>);

struct Held {
    /// Its number in the [`Registry`].
    id: u64,
    size: u64,
    /// Its first bytes, at most [`HEAD`].
    head: Vec<u8>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let gone = access(|registry| registry.release(self.id));
        drop(gone);
    }
}

impl HeldDownload {
    pub(crate) fn new(checked: Checked) -> Self {
        let (file, size, mut head) = checked.into_parts();
        head.truncate(HEAD);
        head.shrink_to_fit();
        let id = access(|registry| registry.keep(file));
        Self(Arc::new(Held { id, size, head }))
    }

    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// The file as a `Blob` of type `mime`, which the browser does not copy for it; `None`
    /// once it was let go of. `mime` goes by the app's own rules, never by what the sender
    /// says (`upload::download_mime`, `video::Format::playback_mime`): the page's own
    /// origin is the `Blob`'s.
    #[cfg(target_family = "wasm")]
    pub fn blob(&self, mime: &str) -> Option<web_sys::Blob> {
        let held = access(|registry| registry.get(self.0.id))?;
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(mime);
        web_sys::Blob::new_with_blob_sequence_and_options(&js_sys::Array::of1(&held), &bag)
            .ok()
            .filter(|blob| blob.size() == held.size())
    }

    /// Whether the file is still held (its number, for a test that lets go of this).
    #[cfg(test)]
    pub(crate) fn watch(&self) -> impl Fn() -> bool + use<> {
        let id = self.0.id;
        move || access(|registry| registry.get(id)).is_some()
    }
}

impl PartialEq for HeldDownload {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for HeldDownload {}

/// Hand-written: the first bytes are the user's; the size says enough.
impl std::fmt::Debug for HeldDownload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Held({} bytes)", self.0.size)
    }
}

/// Lets go of every file [`HeldDownload`]s name, whoever still has one: the login they
/// belonged to has ended, or the page stops.
#[cfg(target_family = "wasm")]
pub fn let_go_of_held_downloads() {
    let gone = access(Registry::take_all);
    drop(gone);
}

/// The files outside, by the numbers [`HeldDownload`]s name them with.
struct Registry<T> {
    /// The number of the next one. A number is never given again, not after
    /// [`Self::take_all`] either: a name that is still about then must not let go of a
    /// later login's file.
    next: u64,
    files: BTreeMap<u64, T>,
}

impl<T: Clone> Registry<T> {
    const fn new() -> Self {
        Self {
            next: 1,
            files: BTreeMap::new(),
        }
    }

    fn keep(&mut self, file: T) -> u64 {
        let id = self.next;
        self.next += 1;
        self.files.insert(id, file);
        id
    }

    #[cfg(any(target_family = "wasm", test))]
    fn get(&self, id: u64) -> Option<T> {
        self.files.get(&id).cloned()
    }

    /// The file is the caller's to drop, once the registry is no longer borrowed.
    fn release(&mut self, id: u64) -> Option<T> {
        self.files.remove(&id)
    }

    /// As [`Self::release`], all of them.
    #[cfg(any(target_family = "wasm", test))]
    fn take_all(&mut self) -> BTreeMap<u64, T> {
        std::mem::take(&mut self.files)
    }
}

/// Does `what` with the page's registry.
#[cfg(target_family = "wasm")]
fn access<R>(what: impl FnOnce(&mut Registry<OutsideFile>) -> R) -> R {
    thread_local! {
        static HELD: std::cell::RefCell<Registry<OutsideFile>> =
            const { std::cell::RefCell::new(Registry::new()) };
    }
    HELD.with_borrow_mut(what)
}

/// Natively one for all threads: a download is made on one and taken on another.
#[cfg(not(target_family = "wasm"))]
fn access<R>(what: impl FnOnce(&mut Registry<OutsideFile>) -> R) -> R {
    static HELD: std::sync::Mutex<Registry<OutsideFile>> = std::sync::Mutex::new(Registry::new());
    what(&mut crate::locks::lock_or_recover(&HELD))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(bytes: &[u8]) -> HeldDownload {
        HeldDownload::new(Checked::of(bytes))
    }

    #[test]
    fn a_held_download_is_let_go_of_with_its_last_clone() {
        let first = held(b"some file");
        let is_held = first.watch();
        let second = first.clone();
        drop(first);
        assert!(is_held(), "a clone is still about");
        assert_eq!(Content::Held(second.clone()).to_vec(), b"some file");
        drop(second);
        assert!(!is_held());
    }

    #[test]
    fn a_held_download_keeps_its_size_and_only_its_first_bytes() {
        let bytes: Vec<u8> = (0..200).collect();
        let content = Content::Held(held(&bytes));
        assert_eq!(content.size(), 200);
        assert_eq!(content.head(), &bytes[..HEAD]);
        assert_eq!(Content::Bytes(bytes.clone()).head(), &bytes[..HEAD]);
        assert_eq!(Content::Held(held(b"short")).head(), b"short");
        assert_eq!(Content::Held(held(b"")).size(), 0);
    }

    #[test]
    fn the_debug_output_of_a_content_is_its_size() {
        assert_eq!(
            format!("{:?}", Content::Held(held(b"classified"))),
            "Held(10 bytes)"
        );
        assert_eq!(
            format!("{:?}", Content::Bytes(b"classified".to_vec())),
            "Bytes(10 bytes)"
        );
    }

    /// A name left over from a login that ended lets go of nothing of the next one.
    #[test]
    fn a_number_is_never_given_again_after_all_were_let_go_of() {
        let mut registry = Registry::new();
        let before = registry.keep("before");
        assert_eq!(registry.take_all().len(), 1);
        assert_eq!(registry.get(before), None);
        let after = registry.keep("after");
        assert_ne!(before, after);
        assert_eq!(registry.release(before), None);
        assert_eq!(registry.get(after), Some("after"));
    }
}
