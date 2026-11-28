//! Pure rules for files in the browser (docs/WEB-PHASE-2.md §4): picker attributes,
//! pre-read size checks against [`LARGE_FILE`], fallback names for unnamed pasted files,
//! drag-type detection and download defaults. Tested natively in `cargo test --workspace`.

use std::time::Duration;

use matrix_rat_engine::engine::LARGE_FILE;

/// The `accept` attribute when the app asks for pictures only (avatars).
pub const IMAGE_ACCEPT: &str = "image/*";

/// How long an object URL for a download stays valid before `URL.revokeObjectURL` frees
/// it. Revoking synchronously races with browsers starting the download fetch, and iOS
/// Safari shows a confirmation sheet before fetching the `blob:` URL; 60 seconds gives
/// the user time to confirm while still releasing the blob memory afterwards.
pub const REVOKE_DELAY: Duration = Duration::from_secs(60);

/// Attributes of the hidden `<input type="file">` for an `OsRequest::PickFiles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerAttrs {
    /// Value for `accept`, or `None` to remove the attribute and allow any file.
    pub accept: Option<&'static str>,
    /// Whether the picker allows choosing several files at once.
    pub multiple: bool,
}

/// Attributes for `<input type="file">` from `OsRequest::PickFiles`.
pub fn picker_attrs(images_only: bool, multiple: bool) -> PickerAttrs {
    PickerAttrs {
        accept: images_only.then_some(IMAGE_ACCEPT),
        multiple,
    }
}

/// Whether a browser `File` (whose `size` is a JS `f64`) may be read into memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeDecision {
    /// Within [`LARGE_FILE`]: safe to read via `File.arrayBuffer()`.
    Read(u64),
    /// Strictly above [`LARGE_FILE`]: report `Picked::TooLarge` without reading bytes.
    TooLarge(u64),
    /// Non-finite (`NaN`, `±Infinity`) or negative: invalid metadata, never read.
    Invalid,
}

/// Checks `File.size` before calling `File.arrayBuffer()`.
///
/// Anything strictly above [`LARGE_FILE`] is refused without reading it; non-finite or
/// negative values are marked invalid so a malformed `File` is never read either.
pub fn check_size(size: f64) -> SizeDecision {
    if !size.is_finite() || size < 0.0 {
        return SizeDecision::Invalid;
    }
    if size > LARGE_FILE as f64 {
        let reported = if size >= u64::MAX as f64 {
            u64::MAX
        } else {
            (size.ceil() as u64).max(LARGE_FILE + 1)
        };
        return SizeDecision::TooLarge(reported);
    }
    SizeDecision::Read(size.trunc() as u64)
}

/// Whether an actual byte count returned by `arrayBuffer()` exceeds [`LARGE_FILE`].
/// Checked before copying JS bytes into WASM linear memory in case a file grew or
/// misreported its size.
pub fn exceeds_limit(len: u64) -> bool {
    len > LARGE_FILE
}

/// Name to hand to the engine for a picked, pasted or dropped file.
///
/// Real file names are passed through as-is (the engine cleans paths and control
/// characters in `upload::bytes_name`). When the browser gives an empty name — common
/// for pasted screenshots — a fallback name is derived from the MIME essence.
pub fn file_name(raw_name: &str, mime: &str) -> String {
    if !raw_name.trim().is_empty() {
        return raw_name.to_owned();
    }
    let essence = mime.split(';').next().unwrap_or("").trim();
    let fallback = match essence.to_ascii_lowercase().as_str() {
        "image/png" => "image.png",
        "image/jpeg" => "image.jpg",
        "image/gif" => "image.gif",
        "image/webp" => "image.webp",
        "image/avif" => "image.avif",
        "image/bmp" => "image.bmp",
        "text/plain" => "paste.txt",
        "application/pdf" => "file.pdf",
        _ => "file",
    };
    fallback.to_owned()
}

/// Whether a `DragEvent`'s `dataTransfer.types` includes files (so `dragover` /
/// `dragenter` sets `dropEffect` to `"copy"` rather than `"none"`).
pub fn has_files_type<'a>(types: impl IntoIterator<Item = &'a str>) -> bool {
    types.into_iter().any(|kind| kind == "Files")
}

/// `dataTransfer.dropEffect` during `dragenter` / `dragover`: `"copy"` for files,
/// `"none"` otherwise (navigation is still prevented via `preventDefault`).
pub fn drop_effect(has_files: bool) -> &'static str {
    if has_files { "copy" } else { "none" }
}

/// Safe non-empty download filename for `<a download>`. The engine already cleans names
/// with `files::safe_name`; this guards against an empty string.
pub fn download_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "attachment"
    } else {
        trimmed
    }
}

/// Safe non-empty MIME type for a download `Blob`. The engine already picks a safe MIME
/// type with `upload::download_mime`; this guards against an empty string.
pub fn download_mime(mime: &str) -> &str {
    let trimmed = mime.trim();
    if trimmed.is_empty() {
        "application/octet-stream"
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_attributes_follow_images_only_and_multiple() {
        assert_eq!(
            picker_attrs(false, true),
            PickerAttrs {
                accept: None,
                multiple: true,
            }
        );
        assert_eq!(
            picker_attrs(true, false),
            PickerAttrs {
                accept: Some("image/*"),
                multiple: false,
            }
        );
        assert_eq!(
            picker_attrs(true, true),
            PickerAttrs {
                accept: Some("image/*"),
                multiple: true,
            }
        );
        assert_eq!(
            picker_attrs(false, false),
            PickerAttrs {
                accept: None,
                multiple: false,
            }
        );
    }

    #[test]
    fn size_check_enforces_large_file_boundary_and_rejects_bad_numbers() {
        assert_eq!(check_size(0.0), SizeDecision::Read(0));
        assert_eq!(check_size(-0.0), SizeDecision::Read(0));
        assert_eq!(check_size(1.0), SizeDecision::Read(1));
        assert_eq!(
            check_size(LARGE_FILE as f64),
            SizeDecision::Read(LARGE_FILE)
        );
        assert_eq!(
            check_size((LARGE_FILE + 1) as f64),
            SizeDecision::TooLarge(LARGE_FILE + 1)
        );
        // A fractional value just above the limit still rounds up strictly above it.
        assert_eq!(
            check_size(LARGE_FILE as f64 + 0.5),
            SizeDecision::TooLarge(LARGE_FILE + 1)
        );
        assert_eq!(
            check_size(150_000_000.0),
            SizeDecision::TooLarge(150_000_000)
        );
        assert_eq!(check_size(1e30), SizeDecision::TooLarge(u64::MAX));
        assert_eq!(check_size(f64::NAN), SizeDecision::Invalid);
        assert_eq!(check_size(f64::INFINITY), SizeDecision::Invalid);
        assert_eq!(check_size(f64::NEG_INFINITY), SizeDecision::Invalid);
        assert_eq!(check_size(-1.0), SizeDecision::Invalid);
    }

    #[test]
    fn exceeds_limit_matches_large_file_boundary() {
        assert!(!exceeds_limit(0));
        assert!(!exceeds_limit(LARGE_FILE));
        assert!(exceeds_limit(LARGE_FILE + 1));
    }

    #[test]
    fn unnamed_files_get_a_name_from_their_mime_type() {
        // Real names are preserved verbatim for the engine to clean.
        assert_eq!(file_name("report.pdf", "application/pdf"), "report.pdf");
        assert_eq!(
            file_name("../holiday/beach.png", "image/png"),
            "../holiday/beach.png"
        );
        // Empty or blank names (e.g. pasted screenshots) fall back by MIME essence.
        for (mime, expected) in [
            ("image/png", "image.png"),
            ("IMAGE/PNG; charset=binary", "image.png"),
            ("image/jpeg", "image.jpg"),
            ("image/gif", "image.gif"),
            ("image/webp", "image.webp"),
            ("image/avif", "image.avif"),
            ("image/bmp", "image.bmp"),
            ("text/plain; charset=utf-8", "paste.txt"),
            ("application/pdf", "file.pdf"),
            ("application/octet-stream", "file"),
            ("", "file"),
        ] {
            assert_eq!(file_name("", mime), expected, "{mime}");
            assert_eq!(file_name("   ", mime), expected, "blank {mime}");
        }
    }

    #[test]
    fn drag_types_recognise_files_only() {
        assert!(has_files_type(["Files"]));
        assert!(has_files_type(["text/plain", "Files"]));
        assert!(!has_files_type(["text/plain", "text/uri-list"]));
        assert!(!has_files_type(std::iter::empty::<&str>()));
        // HTML Drag and Drop specifies the exact token "Files".
        assert!(!has_files_type(["files"]));
        assert_eq!(drop_effect(true), "copy");
        assert_eq!(drop_effect(false), "none");
    }

    #[test]
    fn download_defaults_cover_empty_name_or_mime() {
        assert_eq!(download_name("report.pdf"), "report.pdf");
        assert_eq!(download_name(""), "attachment");
        assert_eq!(download_name("   "), "attachment");
        assert_eq!(download_mime("text/markdown"), "text/markdown");
        assert_eq!(download_mime(""), "application/octet-stream");
        assert_eq!(download_mime("  "), "application/octet-stream");
    }
}
