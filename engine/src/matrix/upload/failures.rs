//! Why a message of the user's was not sent, in a few words for them ([`failure_reason`]), and
//! whether trying again can help at all ([`file_gone`]). The timeline asks this for every message
//! that the send queue could not send, not for files alone.

use matrix_sdk::QueueWedgeError;
use matrix_sdk::ruma::api::error::{ErrorBody, ErrorKind};

use crate::matrix::reason::explain;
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
    if matches!(error.client_api_error_kind(), Some(ErrorKind::TooLarge)) {
        return TOO_LARGE.to_owned();
    }
    if let Some(answer) = error.as_client_api_error() {
        let said = matches!(answer.body, ErrorBody::Standard(_)).then(|| answer.to_string());
        let told = refused(answer.status_code.as_u16(), said.as_deref());
        return told.unwrap_or_else(|| explain(error));
    }
    let matrix_sdk::Error::SendQueueWedgeError(kept) = error else {
        return explain(error);
    };
    match &**kept {
        QueueWedgeError::MissingMediaContent => FILE_GONE,
        QueueWedgeError::InsecureDevices { .. } => {
            "somebody in the room has a device that is not verified"
        }
        QueueWedgeError::IdentityViolations { .. } => {
            "the identity of somebody in the room changed since you verified them"
        }
        QueueWedgeError::CrossVerificationRequired => "this device is not verified yet",
        QueueWedgeError::ExpiredAccessToken => "the server wants you to log in again",
        QueueWedgeError::InvalidMimeType { .. } => "this kind of file cannot be sent",
        QueueWedgeError::GenericApiError { msg } => return as_kept(msg),
    }
    .to_owned()
}

const TOO_LARGE: &str = "too large for the server";

/// What it means that the server refused a message with `status`. `said`: its own words, after the
/// code it gave them ("[400 / M_UNKNOWN] No"). `None` if it said nothing.
fn refused(status: u16, said: Option<&str>) -> Option<String> {
    Some(match status {
        413 => TOO_LARGE.to_owned(),
        403 => "not allowed in this room".to_owned(),
        429 => "the server asks to slow down".to_owned(),
        _ => short(&format!("the server said: {}", said?)),
    })
}

/// The same after a restart: of an error the send queue keeps only `text`, which the SDK made of
/// it. What the server said begins with its status in there; anything else is for programmers.
fn as_kept(text: &str) -> String {
    let answer = text.strip_prefix("the server returned an error: ");
    let answer = answer.unwrap_or(text);
    let status = answer.strip_prefix('[').and_then(|rest| rest.get(..3));
    status
        .and_then(|status| status.parse().ok())
        .and_then(|status| {
            let in_words = answer.get(4..7) == Some(" / ");
            refused(status, in_words.then_some(answer))
        })
        .unwrap_or_else(|| "something unexpected went wrong".to_owned())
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

    /// After a restart the send queue has only the text of the error: the same is said of it, and
    /// nothing of a text for programmers.
    #[test]
    fn why_a_message_was_not_sent_is_told_the_same_after_a_restart() {
        use crate::logsafe::tests::refused;
        use matrix_sdk::reqwest::StatusCode;
        for (status, kind, expected) in [
            (403, ErrorKind::Forbidden, "not allowed in this room"),
            (413, ErrorKind::TooLarge, "too large for the server"),
            (429, ErrorKind::Unknown, "the server asks to slow down"),
            (
                400,
                ErrorKind::BadJson,
                "the server said: [400 / M_BAD_JSON] No, not that",
            ),
        ] {
            let status = StatusCode::from_u16(status).unwrap();
            let live = refused(status, kind, "No, not that");
            let kept = QueueWedgeError::from(&live);
            assert_eq!(failure_reason(&live), expected);
            let kept = matrix_sdk::Error::SendQueueWedgeError(Box::new(kept));
            assert_eq!(failure_reason(&kept), expected, "{kept}");
        }
        let kept = |error| failure_reason(&matrix_sdk::Error::SendQueueWedgeError(Box::new(error)));
        let user = matrix_sdk::ruma::owned_user_id!("@secret:example.org");
        for error in [
            QueueWedgeError::GenericApiError {
                msg: "error sending request for url (https://secret.example.org/)".to_owned(),
            },
            QueueWedgeError::GenericApiError {
                msg: "[50".to_owned(),
            },
            QueueWedgeError::InsecureDevices {
                user_device_map: [(user.clone(), Vec::new())].into(),
            },
            QueueWedgeError::IdentityViolations { users: vec![user] },
            QueueWedgeError::CrossVerificationRequired,
            QueueWedgeError::ExpiredAccessToken,
            QueueWedgeError::InvalidMimeType {
                mime_type: "secret/x".to_owned(),
            },
        ] {
            let told = kept(error.clone());
            assert_ne!(told, error.to_string());
            for private in ["secret", "sending request", "[50"] {
                assert!(!told.contains(private), "{told}");
            }
        }
    }
}
