//! Why a message of the user's was not sent, in a few words for them ([`failure_reason`]), and
//! whether trying again can help at all ([`file_gone`]). The timeline asks this for every message
//! that the send queue could not send, not for files alone.

use matrix_sdk::QueueWedgeError;
use matrix_sdk::ruma::api::error::ErrorKind;

use crate::text::{sanitize_line, truncate};

/// Why a file's upload failed when the SDK found no file to upload ([`file_gone`]), and
/// what works: trying again cannot help, and the message holds up what is sent after it
/// in the room until it is discarded (Discard in its menu, Del). The browser holds a
/// large file in memory only (`matrix::media_store`), and a reload loses it.
#[cfg(target_family = "wasm")]
const FILE_GONE: &str = "the file was lost when the page reloaded. Discard this message, then \
                         attach the file again. Until you discard it, what you send after it waits.";
/// Natively the SDK's store keeps it until it is uploaded: gone only if that was emptied.
#[cfg(not(target_family = "wasm"))]
const FILE_GONE: &str = "the file to send is gone. Discard this message, then attach the file \
                         again. Until you discard it, what you send after it waits.";

/// Whether a send failed because the SDK found no file to upload: lost for good, so
/// trying again cannot help (`Message::send_lost`).
pub fn file_gone(error: &matrix_sdk::Error) -> bool {
    matches!(error, matrix_sdk::Error::SendQueueWedgeError(wedge)
        if matches!(**wedge, QueueWedgeError::MissingMediaContent))
}

/// Why a message of ours could not be sent, in a few words for the user.
pub fn failure_reason(error: &matrix_sdk::Error) -> String {
    if file_gone(error) {
        return FILE_GONE.to_owned();
    }
    let matrix_sdk::Error::Http(http) = error else {
        return short(&error.to_string());
    };
    if matches!(http.client_api_error_kind(), Some(ErrorKind::TooLarge)) {
        return "too large for the server".to_owned();
    }
    match http.as_client_api_error() {
        Some(api) if api.status_code.as_u16() == 413 => "too large for the server".to_owned(),
        Some(api) if api.status_code.as_u16() == 403 => "not allowed in this room".to_owned(),
        Some(api) if api.status_code.as_u16() == 429 => "the server asks to slow down".to_owned(),
        Some(api) => short(&format!("the server said: {api}")),
        None => "the server could not be reached".to_owned(),
    }
}

/// One line of bounded length without control characters: the text may come from the
/// server.
pub(super) fn short(text: &str) -> String {
    truncate(sanitize_line(text).trim(), 120)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_gone_before_its_upload_says_so() {
        let gone =
            matrix_sdk::Error::SendQueueWedgeError(Box::new(QueueWedgeError::MissingMediaContent));
        assert_eq!(failure_reason(&gone), FILE_GONE);
        assert!(file_gone(&gone));
        // What works is said, and what waits for it: discard it, then attach again.
        let works = "Discard this message, then attach the file again. \
                     Until you discard it, what you send after it waits.";
        assert!(FILE_GONE.ends_with(works), "{FILE_GONE}");
        let other =
            matrix_sdk::Error::SendQueueWedgeError(Box::new(QueueWedgeError::InvalidMimeType {
                mime_type: "x".to_owned(),
            }));
        assert_ne!(failure_reason(&other), FILE_GONE);
        assert!(!file_gone(&other));
    }
}
