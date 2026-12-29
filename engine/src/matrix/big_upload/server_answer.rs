//! What the server says to an upload that the browser made: where the file is now, or why not,
//! in a few words for the user. (Natively the SDK uploads and reads the answer.)

use matrix_sdk::ruma::OwnedMxcUri;

use super::slices::UploadError;
#[cfg(any(target_family = "wasm", test))]
use crate::text::sanitize_line;
use crate::text::truncate;

/// The most of the server's answer to an upload that is read.
#[cfg(any(target_family = "wasm", test))]
const MAX_ANSWER: usize = 64 * 1024;

/// The address to upload to on `homeserver`: its media API's upload, under whatever
/// path the server's address has.
#[cfg(any(target_family = "wasm", test))]
pub(super) fn upload_url(homeserver: &url::Url) -> Option<url::Url> {
    let mut url = homeserver.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["_matrix", "media", "v3", "upload"]);
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

/// What the server's answer to an upload (its `status` and its `text`) says: where the
/// file now is, or why not. The server's words are made safe and short.
#[cfg(any(target_family = "wasm", test))]
pub(super) fn answer(status: u16, text: &str) -> Result<OwnedMxcUri, UploadError> {
    #[derive(serde::Deserialize)]
    struct Uploaded {
        content_uri: String,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Refused {
        errcode: String,
        error: String,
    }
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    // An answer too long to read (a proxy's error page, say) is taken as no text: its
    // status still counts, and a 2xx without an address is not understood.
    let text = if text.len() > MAX_ANSWER { "" } else { text };
    let refused = || serde_json::from_str::<Refused>(text).unwrap_or_default();
    match status {
        200..=299 => match serde_json::from_str::<Uploaded>(text) {
            Ok(Uploaded { content_uri }) => {
                let uri = OwnedMxcUri::from(content_uri);
                if uri.is_valid() {
                    Ok(uri)
                } else {
                    failed("the server's answer was not understood")
                }
            }
            Err(_) => failed("the server's answer was not understood"),
        },
        // No answer at all: the network, or the browser (a page going away).
        0 => failed("the server could not be reached"),
        401 => Err(UploadError::Unauthorized),
        413 => failed("too large for the server"),
        403 => failed("the server did not allow it"),
        429 => failed("the server asks to slow down"),
        _ if refused().errcode == "M_TOO_LARGE" => failed("too large for the server"),
        _ => {
            let Refused { errcode, error } = refused();
            let said = match (errcode.is_empty(), error.is_empty()) {
                (true, true) => format!("the server said: {status}"),
                (false, true) => format!("the server said: {status} {errcode}"),
                (true, false) => format!("the server said: {status}: {error}"),
                (false, false) => format!("the server said: {status} {errcode}: {error}"),
            };
            Err(UploadError::Failed(truncate(
                sanitize_line(&said).trim(),
                120,
            )))
        }
    }
}

/// The end of the browser's upload: what the server's answer says, with the bar at
/// 100% only for a file the server took. The answer's text, `length` long (`None`: no
/// text came), is copied into the app's memory by `read` only when it is short; a
/// longer one is taken as no text (see [`answer`]).
#[cfg(any(target_family = "wasm", test))]
pub(super) fn upload_answered(
    status: u16,
    length: Option<usize>,
    read: impl FnOnce() -> String,
    total: u64,
    progress: &mut impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, UploadError> {
    let text = match length {
        Some(length) if length <= MAX_ANSWER => read(),
        Some(_) | None => String::new(),
    };
    let result = answer(status, &text);
    if result.is_ok() {
        progress(total, total);
    }
    result
}

#[cfg(test)]
mod tests;
