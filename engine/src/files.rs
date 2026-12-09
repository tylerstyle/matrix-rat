//! Files: saving attachments (into a folder on disk or as bytes for a browser download:
//! [`SaveTo`], [`Saved`]), and where a file to send comes from ([`Source`]).
//!
//! The names and the rules are here. The folders the user's environment points to
//! (`HOME`, `user-dirs.dirs`) are found in [`home`]; the files are written in
//! [`write`].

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
/// The browser has no folder to write into: every file is refused (phase 2 gives it
/// downloads).
#[cfg(target_family = "wasm")]
mod write {
    use std::io;
    use std::path::{Path, PathBuf};

    fn refused() -> io::Error {
        io::Error::from(io::ErrorKind::Unsupported)
    }

    pub fn write_new(_dir: &Path, _name: &str, _bytes: &[u8]) -> io::Result<PathBuf> {
        Err(refused())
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

pub use home::{display, resolve_dir};
pub use write::{NewFile, write_new};

use crate::text::sanitize_line;

/// Asked about once before a download this large starts natively. Also the most the
/// browser takes in memory for uploads, archives, and phone downloads
/// (docs/WEB-PHASE-2.md §4).
pub const LARGE_FILE: u64 = 100 * 1000 * 1000;

/// Maximum in-memory download (and video playback) size on desktop browsers: 250 MB
/// (decimal). Phones stay at [`LARGE_FILE`] (100 MB).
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

/// Most one file a phone or tablet sends from the browser: 64 MB (decimal). A touch
/// screen is a coarse pointer, as for [`crate::video::PHONE_MAX_FILE`]. The page holds
/// the file whole, and the SDK's copies to encrypt and upload it: some five times its
/// size at once, which a phone's tab does not survive for much larger ones (1.4.3 lost a
/// 50 MB video's send on an iPhone). 1.6 lifts it with a streaming upload.
pub const PHONE_SEND_LIMIT: u64 = 64 * 1000 * 1000;

/// Most one file the browser sends for the current pointer class: [`PHONE_SEND_LIMIT`]
/// (64 MB) on a phone or tablet, [`LARGE_FILE`] (100 MB) on a computer. The terminal
/// sends from its disk, up to what the server takes.
pub const fn browser_send_limit(phone: bool) -> u64 {
    if phone { PHONE_SEND_LIMIT } else { LARGE_FILE }
}

/// Poster thumbnail extracted from a video frame in the browser before upload.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoThumbnail {
    pub width: u32,
    pub height: u32,
    pub mime: &'static str,
    pub bytes: Arc<[u8]>,
}

/// Hand-written: thumbnail bytes are message content; print dimensions and length only.
impl std::fmt::Debug for VideoThumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoThumbnail")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("mime", &self.mime)
            .field("bytes_len", &self.bytes.len())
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
    pub thumbnail: Option<VideoThumbnail>,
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
/// paste or a drop, docs/WEB-PHASE-2.md §4). Either goes wherever a file is sent: the
/// composer's chips, [`crate::matrix::OutgoingFile`] and the two avatar commands.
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
    },
}

/// Hand-written: a path or a name can say a lot about the user, and the content is
/// theirs. The bytes as a length only.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(_) => f.write_str("Path"),
            Self::Bytes { data, .. } => write!(f, "Bytes({} bytes)", data.len()),
        }
    }
}

impl Source {
    /// The file's path, if it is one on this machine's disk.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Bytes { .. } => None,
        }
    }
}

impl From<PathBuf> for Source {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

/// A file a shell was given (from the browser's file picker, a paste or a drop), as
/// [`crate::engine::App::on_files`] takes it.
pub enum Picked {
    /// Read: in the browser a [`Source::Bytes`].
    Read(Source),
    /// Not read, being larger than the browser sends ([`browser_send_limit`]): it
    /// would sit in memory whole. `App` says why it was not taken; the shell need not
    /// read it for that. A size of 0: it could not be read.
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
/// terminal), or back as bytes in memory for a browser download (docs/WEB-PHASE-2.md §4).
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

/// What a save or archive produced: a file written on disk, or bytes in memory for the
/// browser to download (docs/WEB-PHASE-2.md §4).
#[derive(Clone, PartialEq, Eq)]
pub enum Saved {
    /// Written to this path on disk.
    Path(PathBuf),
    /// Held in memory, ready for [`crate::engine::OsRequest::Download`].
    Bytes {
        /// Cleaned file name (no path, no control characters; see [`safe_name`]).
        name: String,
        /// Content type for the browser's `Blob`.
        mime: String,
        /// The file's bytes.
        data: Vec<u8>,
    },
}

/// Hand-written: a path or a name can say a lot about the user, and the content is
/// theirs. The bytes as a length only.
impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(_) => f.write_str("Path"),
            Self::Bytes { data, .. } => write!(f, "Bytes({} bytes)", data.len()),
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

        let bytes = Saved::Bytes {
            name: "secret-plan.pdf".to_owned(),
            mime: "application/x-secret".to_owned(),
            data: b"classified payload".to_vec(),
        };
        let shown = format!("{bytes:?}");
        assert_eq!(shown, "Bytes(18 bytes)");
        for leaked in ["secret-plan", "x-secret", "classified", "payload"] {
            assert!(!shown.contains(leaked), "{shown}");
        }
    }
}
