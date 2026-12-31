//! Why a message of the user's was not sent, in a few words for them ([`failure_reason`]), and
//! whether trying again can help at all ([`file_gone`]). The timeline asks this for every message
//! that the send queue could not send, not for files alone.

use matrix_sdk::QueueWedgeError;
use matrix_sdk::ruma::api::error::{ErrorBody, ErrorKind};

use crate::logsafe::Why;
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
    // The mark that the send queue puts on it is all that is left after a restart, so it goes first.
    if let Some(told) = marked(&QueueWedgeError::from(error)) {
        return told.to_owned();
    }
    let answer = Answer::kept(error).or_else(|| Answer::given(error));
    answer.map_or_else(|| explain(error), |answer| answer.in_words())
}

/// What the server answered when it refused a message.
struct Answer {
    status: u16,
    is_too_large: bool,
    /// Its own words, after the code it gave them ("[400 / M_UNKNOWN] No"), if it said any.
    said: Option<String>,
}

impl Answer {
    /// The answer that `error` is.
    fn given(error: &matrix_sdk::Error) -> Option<Self> {
        let answer = error.as_client_api_error()?;
        Some(Self {
            status: answer.status_code.as_u16(),
            is_too_large: matches!(error.client_api_error_kind(), Some(ErrorKind::TooLarge)),
            said: matches!(answer.body, ErrorBody::Standard(_)).then(|| answer.to_string()),
        })
    }

    /// The answer that `error` was, if it is one that the send queue kept. That is only a text then, such
    /// as "the server returned an error: [403 / M_FORBIDDEN] You may not" (ruma-common 0.21.0,
    /// `api::error`).
    fn kept(error: &matrix_sdk::Error) -> Option<Self> {
        let matrix_sdk::Error::SendQueueWedgeError(wedge) = error else {
            return None;
        };
        let QueueWedgeError::GenericApiError { msg } = &**wedge else {
            return None;
        };
        let answer = msg.strip_prefix("the server returned an error: ")?;
        let (code, _) = answer.strip_prefix('[')?.split_once(']')?;
        // Without a code of Matrix the rest is no sentence, but whatever came.
        let (status, kind) = match code.split_once(" / ") {
            Some((status, kind)) => (status, Some(kind)),
            None => (code, None),
        };
        Some(Self {
            status: status.parse().ok()?,
            is_too_large: kind == Some("M_TOO_LARGE"),
            said: kind.map(|_| answer.to_owned()),
        })
    }

    fn in_words(&self) -> String {
        match (self.status, &self.said) {
            _ if self.is_too_large => "too large for the server".to_owned(),
            (413, _) => "too large for the server".to_owned(),
            (403, _) => "not allowed in this room".to_owned(),
            (429, _) => "the server asks to slow down".to_owned(),
            (_, Some(said)) => short(&format!("the server said: {said}")),
            (status, None) => Why::Http { status, code: None }.in_words().to_owned(),
        }
    }
}

/// What it means that the send queue put `mark` on a message that is not sent. The mark's own text is
/// for programmers, and may name people and addresses. `None` for the one that says nothing but this
/// text, which may be an answer of the server ([`Answer::kept`]).
fn marked(mark: &QueueWedgeError) -> Option<&'static str> {
    Some(match mark {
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
        QueueWedgeError::GenericApiError { .. } => return None,
    })
}

/// One line of bounded length without control characters: the text may come from the
/// server.
pub(super) fn short(text: &str) -> String {
    truncate(sanitize_line(text).trim(), 120)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error of a request that was answered with `status` and `body`.
    fn answered(status: u16, body: ErrorBody) -> matrix_sdk::Error {
        use matrix_sdk::HttpError;
        use matrix_sdk::ruma::api::client::uiaa::UiaaResponse;
        use matrix_sdk::ruma::api::error::FromHttpResponseError;
        let answer = body.into_error(status.try_into().unwrap());
        let answer = FromHttpResponseError::Server(UiaaResponse::MatrixError(answer));
        HttpError::from(answer).into()
    }

    /// After a restart, and where only the store knows that something was refused.
    #[test]
    fn an_answer_that_the_send_queue_kept_is_said_like_a_fresh_one() {
        use matrix_sdk::ruma::api::error::{StandardErrorBody, UnknownTokenErrorData};

        for (status, kind, words) in [
            (403, ErrorKind::Forbidden, "not allowed in this room"),
            (413, ErrorKind::Unknown, "too large for the server"),
            (400, ErrorKind::TooLarge, "too large for the server"),
            (429, ErrorKind::Unknown, "the server asks to slow down"),
            (
                401,
                ErrorKind::UnknownToken(UnknownTokenErrorData::new()),
                "the server wants you to log in again",
            ),
            (
                500,
                ErrorKind::Unknown,
                "the server said: [500 / M_UNKNOWN] no",
            ),
        ] {
            let body = ErrorBody::Standard(StandardErrorBody::new(kind, "no".to_owned()));
            let fresh = answered(status, body);
            assert_eq!(failure_reason(&fresh), words);
            let kept = QueueWedgeError::from(&fresh);
            assert_eq!(failure_reason(&kept.into()), words);
        }
        // The last ones say something in brackets, but are no answers of the server. Their text is one
        // of a library, and is not told.
        for other in [
            "",
            "no answer",
            "the server returned an error: [no number] no",
            "the server returned an error: [403",
            "[403 / M_FORBIDDEN] no",
            "error 7 [429] while reading",
        ] {
            let msg = other.to_owned();
            let kept = QueueWedgeError::GenericApiError { msg };
            let words = "something unexpected went wrong";
            assert_eq!(failure_reason(&kept.into()), words, "{other:?}");
        }
    }

    /// Something between here and the server answered in its place: its status is told, and nothing of
    /// what it sent.
    #[test]
    fn an_answer_without_words_of_the_server_is_told_by_its_status() {
        for (status, words) in [
            (403, "not allowed in this room"),
            (404, "the server refused"),
            (502, "the server has a problem; try again later"),
        ] {
            let body = ErrorBody::Json(serde_json::json!({ "page": "secret" }));
            let fresh = answered(status, body);
            assert_eq!(failure_reason(&fresh), words);
            let kept = QueueWedgeError::from(&fresh);
            assert!(kept.to_string().contains("secret"), "the queue keeps it");
            assert_eq!(failure_reason(&kept.into()), words);
        }
    }

    #[test]
    fn a_mark_of_the_send_queue_is_told_without_its_own_text() {
        let user = matrix_sdk::ruma::owned_user_id!("@secret:example.org");
        for mark in [
            QueueWedgeError::GenericApiError {
                msg: "error sending request for url (https://secret.example.org/)".to_owned(),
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
            let text = mark.to_string();
            let told = failure_reason(&mark.into());
            assert_ne!(told, text);
            for private in ["secret", "sending request"] {
                assert!(!told.contains(private), "{told}");
            }
        }
    }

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
