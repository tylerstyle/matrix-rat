//! A file named by its path in a text field: the choices that Tab finds are listed in one line,
//! and a picture for an avatar is looked at before it is taken. Attachments have `attach.rs`.

use std::path::PathBuf;

use anyhow::Result;

const PATH_OPTIONS_SHOWN: usize = 6;

/// Formats up to [`PATH_OPTIONS_SHOWN`] file completion candidates for a notice or toast.
pub(crate) fn format_completion_options(options: &[String]) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    let shown = options.len().min(PATH_OPTIONS_SHOWN);
    let mut choices = options[..shown].join("  ");
    if options.len() > shown {
        choices.push_str(&format!("  … and {} more", options.len() - shown));
    }
    Some(choices)
}

/// Validates a typed or dropped path as a single supported image within the server limit,
/// from the picture's start only ([`crate::upload::avatar_header_check`]): the whole is
/// read and decoded once, by the Matrix worker when it is sent, under that read's own
/// progress bounds. Calls `on_open_ok` with the file once it is open and its metadata
/// read, so the caller can switch from the short open/stat bound to the one for reading,
/// and knows which of the paths the text may name is the one being read.
pub(crate) fn validate_avatar_path_with_hooks(
    raw: &str,
    limit: Option<u64>,
    on_open_ok: impl FnOnce(&std::path::Path),
    on_touch_path: &dyn Fn(&std::path::Path),
) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter an image file path first.".to_owned());
    }
    let files = crate::upload::command_files_with_hook(raw, on_touch_path)?;
    // One file, which a command names by its path.
    let [
        crate::upload::Chosen {
            source: crate::files::Source::Path(path),
            ..
        },
    ] = files.as_slice()
    else {
        return Err("Choose a single image file.".to_owned());
    };
    crate::upload::avatar_header_check(path, limit, || on_open_ok(path))?;
    Ok(path.clone())
}

/// A picture on disk as an avatar must be: one this app can read, within the server's
/// limit.
fn avatar_file_check(path: &std::path::Path, limit: Option<u64>) -> Result<(), String> {
    // Only looked at: the worker removes its metadata, or refuses it, when it goes.
    let keep = crate::picture_metadata::Metadata::Keep;
    let prepared =
        crate::upload::prepare(path, keep, limit).map_err(crate::upload::NotReady::told)?;
    if prepared.picture.is_none() || !prepared.mime.starts_with("image/") {
        return Err(format!("{} is not a supported image", prepared.name));
    }
    Ok(())
}

/// Checks a picked avatar (in the browser: bytes) as
/// [`validate_avatar_path_with_hooks`] checks a typed path: a picture this app can read, by its
/// content, within the server's limit. The file picker's `accept` and the type the file came with
/// are no check.
pub(crate) fn validate_avatar_source(
    source: &crate::files::Source,
    limit: Option<u64>,
) -> Result<(), String> {
    match source {
        crate::files::Source::Path(path) => avatar_file_check(path, limit),
        crate::files::Source::Bytes { name, data, .. } => {
            crate::upload::avatar_type(&crate::upload::bytes_name(name), data, limit).map(|_| ())
        }
        crate::files::Source::Picked(file) => Err(crate::upload::too_large_for_a_picture(file)),
    }
}
