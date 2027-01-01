//! Files: saving attachments (into a folder on disk or as bytes for a browser download:
//! [`SaveTo`], [`Saved`]), and where a file to send comes from ([`Source`]).
//!
//! The names and the rules are here. The folders the user's environment points to
//! (`HOME`, `user-dirs.dirs`) are found in [`home`]; the files are written in
//! [`write`](mod@write).

mod content;
#[cfg(not(target_family = "wasm"))]
mod home;
/// The browser has no home folder, no `HOME` and no `user-dirs.dirs`: a folder is
/// taken and shown as it was given.
#[cfg(target_family = "wasm")]
mod home {
    use std::path::{Path, PathBuf};

    pub fn resolve_dir(setting: &str) -> PathBuf {
        PathBuf::from(setting.trim())
    }

    pub fn display(path: &Path) -> String {
        path.display().to_string()
    }
}
#[cfg(not(target_family = "wasm"))]
mod write;
/// The browser has no folder to write into: every file is refused. What is
/// saved there goes out as a download of the browser's (`OsRequest::Download`).
#[cfg(target_family = "wasm")]
mod write {
    use std::io;
    use std::path::{Path, PathBuf};

    fn refused() -> io::Error {
        io::Error::from(io::ErrorKind::Unsupported)
    }

    /// Never made: [`NewFile::create`] refuses.
    pub enum NewFile {}

    impl NewFile {
        pub fn create(_dir: &Path, _name: &str) -> io::Result<Self> {
            Err(refused())
        }

        pub fn finish(self) -> io::Result<PathBuf> {
            match self {}
        }
    }

    impl io::Write for NewFile {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            match *self {}
        }

        fn flush(&mut self) -> io::Result<()> {
            match *self {}
        }
    }
}

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_family = "wasm")]
pub use content::let_go_of_held_downloads;
pub use content::{Content, HeldDownload};
pub(crate) use content::{HEAD as CONTENT_HEAD, OutsideFile};
pub use home::{display, resolve_dir};
pub use write::NewFile;
#[cfg(not(target_family = "wasm"))]
pub use write::remove_active_partials_bounded;
#[cfg(not(target_family = "wasm"))]
pub use write::remove_leftovers;
#[cfg(not(target_family = "wasm"))]
pub(crate) use write::{partial_name, register_partial, unregister_partial};
// The browser saves through its downloads only (`SaveTo::Download`).
#[cfg(not(target_family = "wasm"))]
pub use write::write_new;

use crate::images::BlurHash;
use crate::text::sanitize_line;

/// Asked about once before a download this large starts natively. Also the most the
/// browser takes for archives and phone downloads (docs/developers/WEB-PHASE-2.md §4).
pub const LARGE_FILE: u64 = 100 * 1000 * 1000;

/// The most a file saved into a folder may have: it goes to the disk piece by piece, so
/// its size costs no memory; the cap keeps a server from filling the disk.
pub const SAVE_MAX: u64 = 4 * 1000 * 1000 * 1000;

/// Why a file is not saved into a folder that takes at most `limit` bytes: its size, if
/// it is known (the sender's word, or the server's), is over it.
pub fn too_large_to_save(name: &str, size: Option<u64>, limit: u64) -> String {
    use crate::images::{human_size_down, human_size_up};
    match size {
        Some(size) => format!(
            "{name} is too large: {}, more than {} is not saved",
            human_size_up(size),
            human_size_down(limit)
        ),
        None => format!(
            "{name} is too large: more than {} is not saved",
            human_size_down(limit)
        ),
    }
}

/// Maximum download (and video playback) size on desktop browsers: 250 MB (decimal).
/// Phones stay at [`LARGE_FILE`] (100 MB).
pub const DESKTOP_DOWNLOAD_LIMIT: u64 = 250 * 1000 * 1000;

/// Browser download limit in bytes for the current pointer class (100 MB on phones,
/// 250 MB on desktop).
pub const fn browser_download_limit(phone: bool) -> u64 {
    if phone {
        LARGE_FILE
    } else {
        DESKTOP_DOWNLOAD_LIMIT
    }
}

/// Most one file the browser sends, on a phone or tablet as on a computer: 100 MiB,
/// or the server's limit where that is smaller (`App::send_limit`). The terminal sends
/// from its disk, up to what the server takes.
pub const BROWSER_SEND_LIMIT: u64 = 100 * 1024 * 1024;

/// Files larger than this (and any additional files in a browser batch that would push
/// cumulative in-memory attachments past this 20 MB threshold) go the browser's own way
/// (`docs/developers/WEB-PHASE-2.md` §4): read slice by slice, encrypted as they come,
/// gathered outside the app's memory and uploaded around the SDK's send queue one at a
/// time in pick order ([`PickedFile`], `matrix::big_upload`). Smaller in-memory files that
/// fit within the 20 MB cumulative batch budget go through the send queue, which takes some five times
/// a file's size at once (1.4.3 lost a 50 MB video's send on an iPhone; in the browser
/// check a 50 MB file took the app's memory to 273 MB). 20 MB since 1.6.1, once a 79 MB
/// file had gone out this way from an iPhone: it costs some 2 MB of memory, whatever the
/// file's size. The price: a sliced upload is tried again only while the page stays open.
pub const BIG_FILE: u64 = 20 * 1000 * 1000;

/// A small version the browser made before upload, outside wasm memory: a video's poster
/// (a frame of it), or a large picture's thumbnail (`crate::upload::small_version_box`).
/// Checked against the engine's bounds before it is sent.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserThumbnail {
    pub width: u32,
    pub height: u32,
    pub mime: &'static str,
    pub bytes: Arc<[u8]>,
    /// A blurred preview of it, made of the same canvas.
    pub blurhash: Option<BlurHash>,
}

/// Hand-written: thumbnail bytes and the blurred preview are message content; print
/// dimensions and length only.
impl std::fmt::Debug for BrowserThumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserThumbnail")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("mime", &self.mime)
            .field("bytes_len", &self.bytes.len())
            .field("blurhash", &self.blurhash.is_some())
            .finish()
    }
}

/// Optional video dimensions, duration and poster thumbnail extracted in the browser
/// before upload (fail-open: absent whenever decoding is skipped or fails).
#[derive(Clone, PartialEq, Eq)]
pub struct VideoMeta {
    pub width: u32,
    pub height: u32,
    pub duration: Option<Duration>,
    pub thumbnail: Option<BrowserThumbnail>,
}

/// Hand-written: print only bounds/shape, never thumbnail bytes.
impl std::fmt::Debug for VideoMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoMeta")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("duration", &self.duration)
            .field("thumbnail", &self.thumbnail)
            .finish()
    }
}

/// Where a file to send comes from: a path on this machine's disk (the terminal: typed,
/// dropped, pasted, recorded), or its bytes in memory (the browser: its file picker, a
/// paste or a drop, docs/developers/WEB-PHASE-2.md §4), or a big file the browser holds for us
/// ([`PickedFile`]). Each goes wherever a file is sent: the composer's chips,
/// [`crate::matrix::OutgoingFile`] and the two avatar commands (which refuse a big one).
#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    /// A file on this machine's disk, read when it is sent.
    Path(PathBuf),
    /// A file's content, held in memory.
    Bytes {
        /// Its name as it was given (the browser's `File.name`): cleaned before it is
        /// shown or sent ([`crate::upload::chosen`]).
        name: String,
        /// Its type as it was given (the browser's `File.type`), maybe empty: a hint
        /// only, the content and the name come first.
        mime: String,
        /// Shared: the chip, the command and what waits for the worker's answer hold the
        /// same bytes.
        data: Arc<[u8]>,
        /// Optional video dimensions, duration and poster frame extracted in the browser
        /// when the picked file is a video (fail-open: `None` on any decode/codec failure).
        video: Option<VideoMeta>,
        /// A large picture's small version, made by the browser (`None` natively, for a
        /// picture small enough to be its own, and whenever the browser could not):
        /// in the browser no picture is decoded in wasm for one.
        small: Option<BrowserThumbnail>,
    },
    /// A file held by the browser outside wasm memory — either larger than [`BIG_FILE`]
    /// or spilled past the 20 MB cumulative in-memory batch budget — read in slices only
    /// as it is sent.
    Picked(PickedFile),
}

/// Hand-written: a path or a name can say a lot about the user, and the content is
/// theirs. The bytes as a length only.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(_) => f.write_str("Path"),
            Self::Bytes { data, .. } => write!(f, "Bytes({} bytes)", data.len()),
            Self::Picked(file) => write!(f, "Picked({} bytes)", file.size()),
        }
    }
}

impl Source {
    /// The file's path, if it is one on this machine's disk.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Bytes { .. } | Self::Picked(_) => None,
        }
    }
}

/// A file the browser's file picker (or a paste, or a drop) gave that is held outside
/// wasm memory — either over [`BIG_FILE`] or spilled past the 20 MB cumulative in-memory
/// batch budget. The page holds the file itself (its `File`, which reads it from the disk
/// when asked); this names it, with what the page said of it. Clones are the same file;
/// the page lets go of it when the last one goes. Only while the page lives: a reload
/// loses it, and the user picks it again.
#[derive(Clone)]
pub struct PickedFile(Arc<HeldFile>);

/// What a [`PickedFile`] says of its file.
struct HeldFile {
    /// Its number in [`held`]: what the browser holds is found by it.
    id: u64,
    /// Its name as it was given (the browser's `File.name`): cleaned before it is
    /// shown or sent ([`crate::upload::bytes_name`]).
    name: String,
    /// Its type as it was given (the browser's `File.type`), maybe empty: a hint only.
    mime: String,
    size: u64,
    /// Snapshot of `File.lastModified` (ms since epoch) from the browser picker so picking
    /// the same spilled file twice is caught as already attached.
    last_modified: Option<i64>,
    /// What the browser found of a video (its size, length and a poster frame).
    video: Option<VideoMeta>,
    /// A large picture's small version, made by the browser before spilling a `<= BIG_FILE`
    /// photo out of wasm memory (none for files larger than `BIG_FILE` or non-pictures).
    small: Option<BrowserThumbnail>,
    /// The file itself, natively: only tests make one there.
    #[cfg(not(target_family = "wasm"))]
    bytes: Arc<[u8]>,
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        held::release(self.id);
    }
}

impl PartialEq for PickedFile {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for PickedFile {}

/// Hand-written: the name is the user's; the size says enough.
impl std::fmt::Debug for PickedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PickedFile({} bytes)", self.0.size)
    }
}

impl PickedFile {
    /// The browser's `file`, called `name`, of type `mime`, `size` bytes long, with what
    /// was found of it if it is a video or a spilled-over picture thumbnail.
    #[cfg(target_family = "wasm")]
    pub fn new(
        file: web_sys::File,
        name: String,
        mime: String,
        size: u64,
        video: Option<VideoMeta>,
        small: Option<BrowserThumbnail>,
    ) -> Self {
        let last_modified = {
            let lm = file.last_modified();
            lm.is_finite().then_some(lm.trunc() as i64)
        };
        let id = held::keep(file);
        Self(Arc::new(HeldFile {
            id,
            name,
            mime,
            size,
            last_modified,
            video,
            small,
        }))
    }

    /// A file of these bytes, as the browser would hold it.
    #[cfg(test)]
    pub(crate) fn from_bytes(name: &str, mime: &str, bytes: Vec<u8>) -> Self {
        Self(Arc::new(HeldFile {
            id: held::next(),
            name: name.to_owned(),
            mime: mime.to_owned(),
            size: bytes.len() as u64,
            last_modified: None,
            video: None,
            small: None,
            bytes: bytes.into(),
        }))
    }

    /// A file said to be `size` bytes long that holds none: for what looks only at the
    /// size, such as the app's limits (a test needs no 100 MB for them).
    #[cfg(test)]
    pub(crate) fn sized(name: &str, mime: &str, size: u64) -> Self {
        Self(Arc::new(HeldFile {
            id: held::next(),
            name: name.to_owned(),
            mime: mime.to_owned(),
            size,
            last_modified: None,
            video: None,
            small: None,
            bytes: Vec::new().into(),
        }))
    }

    /// The same, with a `last_modified` timestamp (ms since epoch) for duplicate tests.
    #[cfg(test)]
    pub(crate) fn with_last_modified(self, last_modified: i64) -> Self {
        let held = &self.0;
        Self(Arc::new(HeldFile {
            id: held::next(),
            name: held.name.clone(),
            mime: held.mime.clone(),
            size: held.size,
            last_modified: Some(last_modified),
            video: held.video.clone(),
            small: held.small.clone(),
            bytes: Arc::clone(&held.bytes),
        }))
    }

    /// The same, with what the browser found of a video.
    #[cfg(test)]
    pub(crate) fn with_video(self, video: VideoMeta) -> Self {
        let held = &self.0;
        Self(Arc::new(HeldFile {
            id: held::next(),
            name: held.name.clone(),
            mime: held.mime.clone(),
            size: held.size,
            last_modified: held.last_modified,
            video: Some(video),
            small: held.small.clone(),
            bytes: Arc::clone(&held.bytes),
        }))
    }

    /// The same, with a browser-made picture thumbnail.
    #[cfg(test)]
    pub(crate) fn with_small(self, small: BrowserThumbnail) -> Self {
        let held = &self.0;
        Self(Arc::new(HeldFile {
            id: held::next(),
            name: held.name.clone(),
            mime: held.mime.clone(),
            size: held.size,
            last_modified: held.last_modified,
            video: held.video.clone(),
            small: Some(small),
            bytes: Arc::clone(&held.bytes),
        }))
    }

    pub fn last_modified(&self) -> Option<i64> {
        self.0.last_modified
    }

    /// Its number: the same for every clone.
    pub(crate) fn id(&self) -> u64 {
        self.0.id
    }

    /// Its name as it was given (to be cleaned: [`crate::upload::bytes_name`]).
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Its type as it was given, maybe empty.
    pub fn mime(&self) -> &str {
        &self.0.mime
    }

    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// What the browser found of it, if it is a video.
    pub fn video(&self) -> Option<&VideoMeta> {
        self.0.video.as_ref()
    }

    /// A large picture's small version made by the browser, if any.
    pub fn small(&self) -> Option<&BrowserThumbnail> {
        self.0.small.as_ref()
    }

    /// The browser's file, while the page holds it (as long as this lives).
    #[cfg(target_family = "wasm")]
    pub(crate) fn file(&self) -> Option<web_sys::File> {
        held::get(self.0.id)
    }

    /// The file itself, natively (only tests make one there).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn bytes(&self) -> &Arc<[u8]> {
        &self.0.bytes
    }
}

/// The browser's files that [`PickedFile`]s name, by their numbers: the page's own
/// objects stay on the page's thread, and out of the app's types (which go between
/// threads natively).
mod held {
    #[cfg(any(target_family = "wasm", test))]
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(any(target_family = "wasm", test))]
    static NEXT: AtomicU64 = AtomicU64::new(1);

    #[cfg(any(target_family = "wasm", test))]
    pub(super) fn next() -> u64 {
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    #[cfg(target_family = "wasm")]
    thread_local! {
        static FILES: std::cell::RefCell<std::collections::HashMap<u64, web_sys::File>> =
            std::cell::RefCell::default();
    }

    #[cfg(target_family = "wasm")]
    pub(super) fn keep(file: web_sys::File) -> u64 {
        let id = next();
        FILES.with_borrow_mut(|files| files.insert(id, file));
        id
    }

    #[cfg(target_family = "wasm")]
    pub(super) fn get(id: u64) -> Option<web_sys::File> {
        FILES.with_borrow(|files| files.get(&id).cloned())
    }

    #[cfg(target_family = "wasm")]
    pub(super) fn release(id: u64) {
        FILES.with_borrow_mut(|files| files.remove(&id));
    }

    /// Natively the bytes are the file's own (`HeldFile::bytes`): nothing is held here.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn release(_id: u64) {}
}

impl From<PathBuf> for Source {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

/// A file a shell was given (from the browser's file picker, a paste or a drop), as
/// [`crate::engine::App::on_files_for`] takes it.
pub enum Picked {
    /// Taken: in the browser a [`Source::Bytes`], or a [`Source::Picked`] for a file
    /// larger than [`BIG_FILE`] or spilled past the batch in-memory budget.
    Read(Source),
    /// Not taken, being larger than the browser sends (`App::send_limit`). `App` says
    /// why; the shell need not read it for that. A size of 0: it could not be read.
    TooLarge { name: String, size: u64 },
}

/// Hand-written, as [`Source`]: no name, no path.
impl std::fmt::Debug for Picked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(source) => write!(f, "Read({source:?})"),
            Self::TooLarge { size, .. } => write!(f, "TooLarge({size} bytes)"),
        }
    }
}

/// Where a saved attachment or archive goes: into a folder on this machine's disk (the
/// terminal), or back to the app for a browser download (docs/developers/WEB-PHASE-2.md §4).
#[derive(Clone, PartialEq, Eq)]
pub enum SaveTo {
    /// A new file in this folder on disk.
    Dir(PathBuf),
    /// Returned as [`Saved::Bytes`] for [`crate::engine::OsRequest::Download`].
    Download,
}

/// Hand-written: a folder's path can say a lot about the user.
impl std::fmt::Debug for SaveTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Dir(_) => "Dir",
            Self::Download => "Download",
        })
    }
}

/// What a save or archive produced: a file written on disk, or one for the browser to
/// download (docs/developers/WEB-PHASE-2.md §4).
#[derive(Clone, PartialEq, Eq)]
pub enum Saved {
    /// Written to this path on disk.
    Path(PathBuf),
    /// Written to this path on disk, and it has no content.
    Empty(PathBuf),
    /// For the browser to download with [`crate::engine::OsRequest::Download`].
    Bytes {
        /// Cleaned file name (no path, no control characters; see [`safe_name`]).
        name: String,
        /// Content type for the browser's `Blob`.
        mime: String,
        /// The file's bytes, or what the page holds them by.
        data: Content,
    },
}

/// Hand-written: a path or a name can say a lot about the user, and the content is
/// theirs. The bytes as a length only.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(_) => f.write_str("Path"),
            Self::Empty(_) => f.write_str("Empty"),
            Self::Bytes { data, .. } => write!(f, "Bytes({} bytes)", data.size()),
        }
    }
}

/// A file name that is safe to create inside the download folder or offer as a browser
/// download. The name comes from whoever sent the file, so it may carry a path, control
/// characters or a leading dot.
pub fn safe_name(name: &str) -> String {
    let cleaned = sanitize_line(name);
    let last = cleaned
        .trim_end_matches(['/', '\\', ' '])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    let mut name: String = last
        .chars()
        .map(|c| if matches!(c, ':' | '\0') { '_' } else { c })
        .collect();
    // File systems limit names to 255 bytes; keep the end, where the extension is.
    while name.len() > 200 {
        name.remove(0);
    }
    // After cutting, so that no cut can bring a dot to the front: never a hidden file.
    let name = name.trim().trim_start_matches(['.', ' ']).to_owned();
    if name.is_empty() {
        "attachment".to_owned()
    } else {
        name
    }
}

/// Whether a saved file may be handed to the desktop's default program right away.
/// The sender chooses the name, so only types that open in a viewer or player qualify;
/// scripts, launchers, web pages, documents with macros and everything unknown do not.
pub fn opens_safely(path: &Path) -> bool {
    const VIEWABLE: [&str; 24] = [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "mp3", "ogg", "oga", "opus", "flac",
        "wav", "m4a", "mp4", "mkv", "webm", "mov", "avi", "txt", "log", "md", "csv", "pdf",
    ];
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| VIEWABLE.contains(&extension.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_strangers_are_made_safe() {
        assert_eq!(safe_name("report.pdf"), "report.pdf");
        assert_eq!(safe_name("../../.ssh/authorized_keys"), "authorized_keys");
        assert_eq!(safe_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(safe_name("/etc/passwd"), "passwd");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("a\u{1b}[31m\nb.txt"), "a[31m b.txt");
        assert_eq!(safe_name(""), "attachment");
        assert_eq!(safe_name("..."), "attachment");
        assert_eq!(safe_name("dir/"), "dir");
        assert_eq!(safe_name("/"), "attachment");
        assert_eq!(safe_name("dir/file.txt/"), "file.txt");
        // Cutting a long name must not bring a dot or a space to the front.
        let hidden = format!("{}.bashrc{}", "x".repeat(20), "a".repeat(193));
        assert!(
            !safe_name(&hidden).starts_with('.'),
            "{}",
            safe_name(&hidden)
        );
        assert_eq!(safe_name(&hidden).len(), 199);
        let long = format!("{}.tar.gz", "x".repeat(400));
        let name = safe_name(&long);
        assert!(name.len() <= 200 && name.ends_with(".tar.gz"));
    }

    #[test]
    fn what_opens_at_once() {
        for (name, safe) in [
            ("a.PNG", true),
            ("b.pdf", true),
            ("c.txt", true),
            ("d.desktop", false),
            ("e.sh", false),
            ("f.html", false),
            ("g.svg", false),
            ("h", false),
            ("i.png.exe", false),
        ] {
            assert_eq!(opens_safely(Path::new(name)), safe, "{name}");
        }
    }

    #[test]
    fn save_types_debug_hides_paths_names_and_bytes() {
        let dir = SaveTo::Dir(PathBuf::from("/home/alice/secret-downloads"));
        assert_eq!(format!("{dir:?}"), "Dir");
        assert_eq!(format!("{:?}", SaveTo::Download), "Download");

        let path = Saved::Path(PathBuf::from("/home/alice/secret-downloads/plan.pdf"));
        assert_eq!(format!("{path:?}"), "Path");
        let empty = Saved::Empty(PathBuf::from("/home/alice/secret-downloads/plan.pdf"));
        assert_eq!(format!("{empty:?}"), "Empty");

        let bytes = Saved::Bytes {
            name: "secret-plan.pdf".to_owned(),
            mime: "application/x-secret".to_owned(),
            data: b"classified payload".to_vec().into(),
        };
        let shown = format!("{bytes:?}");
        assert_eq!(shown, "Bytes(18 bytes)");
        for leaked in ["secret-plan", "x-secret", "classified", "payload"] {
            assert!(!shown.contains(leaked), "{shown}");
        }
    }
}
