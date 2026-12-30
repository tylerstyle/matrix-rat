//! The type of a file, from its first bytes and its name. The type of a file that is saved from a message
//! is made harmless, so that a browser which opens it never runs what a stranger wrote.

use std::path::Path;

use super::picture::picture;
use super::refused::too_large;

/// The type of a picture this app can read, by its content; `None` for anything else.
/// What [`prepare`](fn@super::prepare) makes a picture of, without the small version: the header only.
pub fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(bytes).ok()?;
    picture(bytes, format, false)?;
    Some(format.to_mime_type()).filter(|mime| mime.starts_with("image/"))
}

/// Whether bytes called `name` can be an avatar, as a path is checked for one
/// (`App`'s `validate_avatar_path`): within `limit`, and a picture this app can read,
/// by its content (the file picker's `accept` and the type it was given are no check).
/// Its type; or why not, as a sentence for the user.
pub fn avatar_type(name: &str, data: &[u8], limit: Option<u64>) -> Result<&'static str, String> {
    if let Some(reason) = too_large(name, data.len() as u64, limit) {
        return Err(reason);
    }
    picture_type(data).ok_or_else(|| format!("{name} is not a supported image"))
}

/// Types by the end of the file name, in alphabetical order (it is searched by halving).
pub(super) const BY_EXTENSION: &[(&str, &str)] = &[
    ("7z", "application/x-7z-compressed"),
    ("aac", "audio/aac"),
    ("avi", "video/x-msvideo"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("bz2", "application/x-bzip2"),
    ("css", "text/css"),
    ("csv", "text/csv"),
    ("doc", "application/msword"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("epub", "application/epub+zip"),
    ("flac", "audio/flac"),
    ("gif", "image/gif"),
    ("gz", "application/gzip"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("htm", "text/html"),
    ("html", "text/html"),
    ("ics", "text/calendar"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("json", "application/json"),
    ("m4a", "audio/mp4"),
    // An MP4 by Apple's name (`video/x-m4v`): sent as what it is, which every
    // client plays.
    ("m4v", "video/mp4"),
    ("md", "text/markdown"),
    ("mkv", "video/x-matroska"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("oga", "audio/ogg"),
    ("ogg", "audio/ogg"),
    ("ogv", "video/ogg"),
    ("opus", "audio/ogg"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("ppt", "application/vnd.ms-powerpoint"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("qt", "video/quicktime"),
    ("rtf", "application/rtf"),
    ("svg", "image/svg+xml"),
    ("tar", "application/x-tar"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("txt", "text/plain"),
    ("wav", "audio/wav"),
    ("webm", "video/webm"),
    ("webp", "image/webp"),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("xml", "application/xml"),
    ("xz", "application/x-xz"),
    ("zip", "application/zip"),
    ("zst", "application/zstd"),
];

/// The content type of a browser download called `name` with `bytes`: a decoded picture
/// header first ([`picture_type`], avoiding magic-byte false positives like `BM`/`P1` in
/// text files), else by extension, else by `audio_hint` only when it is a concrete
/// `audio/*` type, else by whether it looks like text. Active document types that could
/// run script in our origin if ever opened (`text/html`, SVG, XML, `+xml`, script) are
/// mapped to `application/octet-stream`.
pub(crate) fn download_mime(name: &str, bytes: &[u8], audio_hint: Option<&str>) -> String {
    let raw = if let Some(mime) = picture_type(bytes) {
        mime.to_owned()
    } else {
        let hint = audio_hint.filter(|hint| {
            hint.trim()
                .parse::<mime::Mime>()
                .is_ok_and(|parsed| parsed.type_() == mime::AUDIO && parsed.subtype() != mime::STAR)
        });
        mime_type(name, bytes, hint)
    };
    safe_download_mime(raw)
}

/// Content types a browser could render as an active document in our origin if a blob
/// download were ever opened instead of saved: never put these on a download `Blob`.
fn safe_download_mime(mime: String) -> String {
    /// A word of the subtype that makes a type a document or a script (`text/html`,
    /// `application/xhtml+xml`, `image/svg+xml`, any `+xml`, `text/javascript`), of any
    /// kind: a sender's `audio/html` too.
    const ACTIVE: [&str; 8] = [
        "html",
        "xhtml",
        "xml",
        "svg",
        "xsl",
        "xslt",
        "javascript",
        "ecmascript",
    ];
    let lower = mime.to_ascii_lowercase();
    let subtype = lower
        .split_once('/')
        .map_or(lower.as_str(), |(_, subtype)| subtype);
    // By its words: "openxmlformats" (a Word file) is no XML that a browser shows.
    let active = subtype
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| ACTIVE.contains(&word));
    if active {
        "application/octet-stream".to_owned()
    } else {
        mime
    }
}

/// The type of a file that is not a picture this app can read: by its name, else by
/// `hint` (the type the browser gave it, when it names one), else by whether it looks
/// like text.
pub(super) fn mime_type(name: &str, bytes: &[u8], hint: Option<&str>) -> String {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if let Some(extension) = extension
        && let Ok(at) = BY_EXTENSION.binary_search_by(|(known, _)| (*known).cmp(extension.as_str()))
    {
        return BY_EXTENSION[at].1.to_owned();
    }
    // Only a type that says something: the browser gives "" for what it does not know,
    // and some give the catch-all (maybe with parameters); a wildcard names no type.
    if let Some(given) = hint
        .and_then(|hint| hint.trim().parse::<mime::Mime>().ok())
        .filter(|given| {
            given.essence_str() != mime::APPLICATION_OCTET_STREAM.essence_str()
                && given.type_() != mime::STAR
                && given.subtype() != mime::STAR
        })
    {
        return given.essence_str().to_owned();
    }
    // Text if the beginning reads as text. A cut through a character at the end of
    // the sample does not count against it.
    let sample = &bytes[..bytes.len().min(8192)];
    let text = match std::str::from_utf8(sample) {
        Ok(text) => Some(text),
        Err(err) if err.error_len().is_none() => {
            std::str::from_utf8(&sample[..err.valid_up_to()]).ok()
        }
        Err(_) => None,
    };
    match text {
        Some(text) if !text.contains(|c: char| c.is_control() && !c.is_whitespace()) => {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
    .to_owned()
}

#[cfg(test)]
mod tests;
