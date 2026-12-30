//! Why a request was not carried out: a code for programs and a sentence for people.

use serde_json::json;

use super::MAX_REASON;
use super::clean::clean_line;

/// Why a request was not carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Not a request this protocol knows, or one with a part missing or out of range.
    BadRequest,
    /// The line was longer than [`MAX_REQUEST_LINE`](super::MAX_REQUEST_LINE); the connection is closed.
    TooLong,
    /// No joined room has that id, name or address.
    NotFound,
    /// Several joined rooms have that name.
    Ambiguous,
    /// Too many connections, listeners or requests at once.
    Busy,
    /// The account's rooms, or the first answer of the server, have not arrived yet.
    NotReady,
    /// The Matrix side could not do it; the message says why.
    Failed,
    /// No answer in time (or a line that was begun and not finished).
    Timeout,
    /// A listener that did not read fast enough was dropped.
    TooSlow,
    /// `serve` is stopping, or its session has ended.
    Stopping,
}

impl Code {
    pub const ALL: [Code; 10] = [
        Code::BadRequest,
        Code::TooLong,
        Code::NotFound,
        Code::Ambiguous,
        Code::Busy,
        Code::NotReady,
        Code::Failed,
        Code::Timeout,
        Code::TooSlow,
        Code::Stopping,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::TooLong => "too_long",
            Self::NotFound => "not_found",
            Self::Ambiguous => "ambiguous",
            Self::Busy => "busy",
            Self::NotReady => "not_ready",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::TooSlow => "too_slow",
            Self::Stopping => "stopping",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == text)
    }
}

/// A request that was not carried out: a code for programs, a sentence for people.
#[derive(Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
}

/// Hand-written: the message of a failure can be the SDK's or a server's own text,
/// which names rooms and people.
impl std::fmt::Debug for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Refusal({})", self.code.as_str())
    }
}

impl Refusal {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, message)
    }

    /// The Matrix side said no: `reason` is its text, cleaned and cut.
    pub fn failed(reason: &str) -> Self {
        Self::new(Code::Failed, clean_line(reason, MAX_REASON))
    }

    pub fn stopping() -> Self {
        Self::new(Code::Stopping, "matrix-rat serve is stopping")
    }

    pub fn line(&self) -> String {
        json!({ "ok": false, "error": self.code.as_str(), "message": self.message }).to_string()
    }
}

/// Why the worker does nothing with a message: the server knows none by that id, or says
/// that it is not the account's to see. `mcp` tells it from other failures by this text.
pub const NO_SUCH_MESSAGE: &str = "there is no such message in this room";
