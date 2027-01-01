//! What the log may say about an error.
//!
//! The text of an error can hold anything: the SDK and the server put room, event and
//! user ids, addresses and their own messages in it, and a system error the path of a
//! file. None of that may reach the log. [`kind`] reduces an error to what helps to find
//! the cause and holds nothing private: an HTTP status and Matrix error code, the kind of
//! a system error, or a fixed word. It goes into a log line like this:
//!
//! `tracing::warn!(why = %logsafe::kind(&err), "could not send typing notice")`
//!
//! ([`kind_any`] for an `anyhow::Error`.)

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use matrix_sdk::authentication::oauth::OAuthError;
use matrix_sdk::authentication::oauth::error::{
    OAuthAuthorizationCodeError, OAuthClientRegistrationError, OAuthDiscoveryError,
    RequestTokenError,
};
use matrix_sdk::encryption::identities::RequestVerificationError;
use matrix_sdk::encryption::recovery::RecoveryError;
use matrix_sdk::encryption::secret_storage::SecretStorageError;
use matrix_sdk::event_cache::EventCacheError;
use matrix_sdk::paginators::PaginatorError;
use matrix_sdk::room::{edit, reply::ReplyError};
use matrix_sdk::ruma::api::error::Error as ServerError;
use matrix_sdk::send_queue::{RoomSendQueueError, RoomSendQueueStorageError};
use matrix_sdk::{ClientBuildError, HttpError, RefreshTokenError};
use matrix_sdk_base::crypto::CryptoStoreError;
use matrix_sdk_ui::timeline;

#[cfg(not(target_family = "wasm"))]
use crate::matrix::KeyringError;
use crate::matrix::PageError;

/// The reduced form of an error, safe to log. Small and `Copy`, so it can be made in
/// the log line itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The server answered with an error: its HTTP status, and the Matrix error code
    /// if it sent one.
    Http { status: u16, code: Option<Code> },
    /// A system call failed: only its kind, never the file it was about.
    Io(std::io::ErrorKind),
    /// The request did not get through, or its answer did not: the connection could not be made,
    /// broke, or took too long.
    Network(&'static str),
    /// A fixed word for the kind of failure, when nothing more precise is known.
    Word(&'static str),
}

/// What a failure says of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// It is there: it answered, also where it said no or where nobody can read what came.
    Answered,
    /// Nobody was there to ask: the connection could not be made, or broke before an answer.
    Nobody,
    /// Nothing. No answer came in time, which a server that is there can need as well, or the
    /// failure was of this device.
    Unknown,
}

/// For a timeout of our own, which is not an error value.
pub const TIMED_OUT: Why = Why::Word("timed out");

/// The SDK's own limit for one request was over.
const REQUEST_TIMED_OUT: Why = Why::Network("timed out");

/// The connection could not be made at all: the server was not asked. (The browser does not tell.)
pub const NO_CONNECTION: Why = Why::Network("no connection");

/// An answer came, and broke off or was none of its kind. The server may have done what it was
/// asked.
pub const BROKEN_ANSWER: Why = Why::Network("broken answer");

/// A client that uses https alone was led to plain http by the server, and did not go
/// there.
pub const PLAIN_HTTP: Why = Why::Network("the server points to an unencrypted address");

/// The server answered, and nobody can read what. It may have done what it was asked.
pub const UNREADABLE_ANSWER: Why = Why::Word("unreadable answer");

/// A token that could not be renewed, whatever became of the request for it.
pub const NO_NEW_TOKEN: Why = Why::Word("token refresh");

/// A message that something was to be done with is not where it was looked for.
pub const NOT_THERE: Why = Why::Word("message not there");

/// The sync's answer could be read, and was none that the sync can go on from.
const UNUSABLE_SYNC_ANSWER: Why = Why::Word("unusable sync answer");

/// The server wants the password, say, before it does what it was asked.
const MORE_IS_ASKED: Why = Why::Word("authentication needed");

/// For the user, where nobody was there to ask ([`Heard::Nobody`]).
pub const NOT_REACHED: &str = "the server could not be reached";

/// When nothing in the error is known.
const OTHER: Why = Why::Word("other");

/// Stops the walk along a chain of causes that never ends.
const MAX_DEPTH: usize = 32;

impl Why {
    /// A word only names a family of failures; the others are the cause itself.
    fn is_precise(self) -> bool {
        !matches!(self, Self::Word(_))
    }

    /// Whether no answer came in time: in one of our own limits, or in the SDK's for one
    /// request. What was asked for may have been done.
    pub fn timed_out(self) -> bool {
        matches!(self, TIMED_OUT | REQUEST_TIMED_OUT)
    }

    /// Whether the server answered with what nobody can read.
    pub fn is_unreadable(self) -> bool {
        matches!(self, UNREADABLE_ANSWER | BROKEN_ANSWER)
    }

    /// What this says of the server. Everybody who wants to know whether it is there goes by this.
    pub fn heard(self) -> Heard {
        match self {
            Self::Http { .. }
            | BROKEN_ANSWER
            | UNREADABLE_ANSWER
            | UNUSABLE_SYNC_ANSWER
            | MORE_IS_ASKED
            | NOT_OFFERED
            | REFUSED_LOGIN
            | LOGIN_TROUBLE
            | LOGIN_ERROR
            // (It was an answer that led there.)
            | PLAIN_HTTP => Heard::Answered,
            REQUEST_TIMED_OUT => Heard::Unknown,
            Self::Network(_) => Heard::Nobody,
            Self::Io(kind) if of_a_connection(kind) => Heard::Nobody,
            Self::Io(_) | Self::Word(_) => Heard::Unknown,
        }
    }

    /// Whether nobody was there to ask.
    pub fn nobody_was_reached(self) -> bool {
        self.heard() == Heard::Nobody
    }

    /// Whether the server said no to what it was asked. One that has a problem or too much to do has
    /// decided nothing: the same may be asked again later.
    pub fn is_refusal(self) -> bool {
        match self {
            Self::Http { status, .. } => {
                (400..500).contains(&status) && status != 408 && status != 429
            }
            REFUSED_LOGIN => true,
            Self::Io(_) | Self::Network(_) | Self::Word(_) => false,
        }
    }

    /// For the user, after "Could not …: ". Our own words, as the log's: nothing of the
    /// error's text is in them, which is written for programmers.
    pub fn in_words(self) -> &'static str {
        if self.nobody_was_reached() {
            return NOT_REACHED;
        }
        match self {
            REQUEST_TIMED_OUT => "it took too long",
            BROKEN_ANSWER => "the server's answer could not be read",
            PLAIN_HTTP => "the server points to an unencrypted address",
            Self::Http { status: 429, .. } => "the server asks to slow down; try again in a moment",
            Self::Http {
                status: 401 | 403, ..
            } => "the server does not allow it",
            Self::Http { status: 500.., .. } => "the server has a problem; try again later",
            Self::Http { status: 408, .. } => "it took too long",
            Self::Http { .. } => "the server refused",
            Self::Network(_) => NOT_REACHED,
            Self::Io(_) => "a file could not be read or written",
            Self::Word("timed out") => "it took too long",
            Self::Word("not logged in") => "this device is not logged in",
            Self::Word("unreadable answer") => "the server's answer could not be read",
            Self::Word("unreadable data") => "the data for it could not be read",
            Self::Word("not enough local data") => "this device does not know enough about it",
            Self::Word("wrong room state") => "your membership in the room does not allow it",
            NOT_THERE => "the message is not there any more",
            Self::Word("invalid input") => "an ID or an address is not valid",
            Self::Word("no key backup") => "there is no key backup",
            NO_NEW_TOKEN => "your login could not be renewed",
            Self::Word("no homeserver") => "no Matrix server was found there",
            Self::Word("OAuth: not offered") => "the server does not offer it",
            Self::Word("OAuth: cancelled") => "it was cancelled in the browser",
            REFUSED_LOGIN => "the server refused",
            LOGIN_TROUBLE => "the server has a problem; try again later",
            LOGIN_ERROR => "the server answered with an error",
            Self::Word(word) if word.starts_with("store") || word.starts_with("event cache") => {
                "this device could not read or write what it keeps"
            }
            Self::Word(_) => "something unexpected went wrong",
        }
    }
}

/// Whether a system call failed over a connection, not over a file.
fn of_a_connection(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind as K;
    matches!(
        kind,
        K::ConnectionRefused
            | K::ConnectionReset
            | K::ConnectionAborted
            | K::NotConnected
            | K::HostUnreachable
            | K::NetworkUnreachable
            | K::NetworkDown
    )
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http {
                status,
                code: Some(code),
            } => write!(f, "HTTP {status} {code}"),
            Self::Http { status, code: None } => write!(f, "HTTP {status}"),
            Self::Io(kind) => write!(f, "io {kind:?}"),
            Self::Network(what) => write!(f, "network: {what}"),
            Self::Word(word) => f.write_str(word),
        }
    }
}

/// A Matrix error code (`M_FORBIDDEN`, or a namespaced one like `ORG.EXAMPLE.CODE`),
/// copied so that [`Why`] can stay `Copy`. The server chooses it, so anything that is
/// not shaped like a code is not kept.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Code {
    len: u8,
    bytes: [u8; Code::MAX],
}

impl Code {
    const MAX: usize = 40;

    fn new(code: &str) -> Self {
        let shaped = !code.is_empty()
            && code.len() <= Self::MAX
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
        let code = if shaped { code } else { "unusual code" };
        let mut bytes = [0; Self::MAX];
        bytes[..code.len()].copy_from_slice(code.as_bytes());
        Self {
            len: code.len() as u8,
            bytes,
        }
    }

    pub fn as_str(&self) -> &str {
        // Only ASCII is ever copied in.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

/// Reduces an error to what may be logged. Walks the chain of causes and keeps the
/// most precise thing it recognises; an error of no known type is "other".
pub fn kind(err: &(dyn Error + 'static)) -> Why {
    let mut found = None;
    let mut next = Some(err);
    for _ in 0..MAX_DEPTH {
        let Some(err) = next else {
            break;
        };
        if let Some(why) = recognise(err) {
            if why.is_precise() {
                return why;
            }
            found.get_or_insert(why);
        }
        next = err.source();
    }
    found.unwrap_or(OTHER)
}

/// [`kind`] for an [`anyhow::Error`], whose context strings are left out like any
/// other text.
pub fn kind_any(err: &anyhow::Error) -> Why {
    kind(err.as_ref())
}

/// Whether `err` itself, not one of its causes, is of a type that is known here.
pub(crate) fn knows(err: &(dyn Error + 'static)) -> bool {
    recognise(err).is_some()
}

/// The error itself, or the same type in a `Box` or an `Arc` (as error types keep
/// their causes).
fn find<'a, T: Error + 'static>(err: &'a (dyn Error + 'static)) -> Option<&'a T> {
    err.downcast_ref::<T>()
        .or_else(|| err.downcast_ref::<Box<T>>().map(|err| &**err))
        .or_else(|| err.downcast_ref::<Arc<T>>().map(|err| &**err))
}

/// The error of matrix-sdk's own that `err` is or holds. Many of the SDK's errors hold one and
/// name only its cause as theirs, or nothing at all: along the chain of causes it is never met.
fn sdk_error<'a>(err: &'a (dyn Error + 'static)) -> Option<&'a matrix_sdk::Error> {
    if let Some(err) = find::<matrix_sdk::Error>(err) {
        return Some(err);
    }
    if let Some(EventCacheError::PaginationError(err)) = find(err) {
        return Some(&**err);
    }
    if let Some(EventCacheError::InitialPaginationError(err)) = find(err) {
        return sdk_error(err);
    }
    if let Some(PaginatorError::SdkError(err)) = find(err) {
        return Some(&**err);
    }
    if let Some(edit::EditError::Fetch(err)) = find(err) {
        return Some(&**err);
    }
    if let Some(ReplyError::Fetch(err)) = find(err) {
        return Some(&**err);
    }
    if let Some(RoomSendQueueError::Edit(err)) = find(err) {
        return sdk_error(err);
    }
    if let Some(RecoveryError::Sdk(err)) = find(err) {
        return Some(err);
    }
    if let Some(RecoveryError::SecretStorage(SecretStorageError::Sdk(err))) = find(err) {
        return Some(err);
    }
    if let Some(SecretStorageError::Sdk(err)) = find(err) {
        return Some(err);
    }
    if let Some(RequestVerificationError::Sdk(err)) = find(err) {
        return Some(err);
    }
    let err = find::<timeline::Error>(err)?;
    if let timeline::Error::Sdk(err) = err {
        return Some(err);
    }
    if let timeline::Error::EventCacheError(err)
    | timeline::Error::PaginationError(timeline::PaginationError::EventCache(err)) = err
    {
        return sdk_error(err);
    }
    if let timeline::Error::PaginationError(timeline::PaginationError::Pagination(err)) = err {
        return sdk_error(err);
    }
    if let timeline::Error::EditError(timeline::EditError::RoomError(err)) = err {
        return sdk_error(err);
    }
    if let timeline::Error::ReplyError(err) = err {
        return sdk_error(err);
    }
    if let timeline::Error::SendQueueError(err) = err {
        return sdk_error(err);
    }
    None
}

/// The failed request that `err` is about, wherever the SDK's errors keep it.
pub(crate) fn request<'a>(err: &'a (dyn Error + 'static)) -> Option<&'a HttpError> {
    let mut request = if let Some(err) = find::<HttpError>(err) {
        err
    } else if let Some(ClientBuildError::Http(err)) = find(err) {
        err
    } else if let Some(OAuthDiscoveryError::Http(err)) = find(err) {
        err
    } else if let Some(OAuthError::Discovery(OAuthDiscoveryError::Http(err))) = find(err) {
        err
    } else if let Some(timeline::Error::RedactError(timeline::RedactError::HttpError(err))) =
        find(err)
    {
        err
    } else {
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign matrix_sdk::Error")]
        match sdk_error(err)? {
            matrix_sdk::Error::Http(err) => err,
            // (These ask the server as well.)
            matrix_sdk::Error::EventCache(err) => return request(&**err),
            matrix_sdk::Error::OAuth(err) => return request(&**err),
            matrix_sdk::Error::ReplyError(err) => return request(err),
            _ => return None,
        }
    };
    for _ in 0..MAX_DEPTH {
        let HttpError::Cached(err) = request else {
            break;
        };
        request = err;
    }
    Some(request)
}

fn recognise(err: &(dyn Error + 'static)) -> Option<Why> {
    if let Some(err) = request(err) {
        return Some(http(err));
    }
    if let Some(err) = sdk_error(err) {
        return Some(sdk(err));
    }
    if let Some(RecoveryError::SecretStorage(err)) = find(err) {
        return recognise(err);
    }
    if let Some(SecretStorageError::Storage(err)) = find(err) {
        return Some(store(err));
    }
    if let Some(err) = find::<CryptoStoreError>(err) {
        return Some(store(err));
    }
    if let Some(err) = find::<matrix_sdk::StoreError>(err) {
        return Some(store(err));
    }
    if let Some(err) = find::<EventCacheError>(err) {
        return Some(event_cache(err));
    }
    if let Some(err) = find::<RoomSendQueueError>(err) {
        return Some(send_queue(err));
    }
    if find::<edit::EditError>(err).is_some() || find::<ReplyError>(err).is_some() {
        return Some(Why::Word("timeline"));
    }
    if let Some(err) = find::<ClientBuildError>(err) {
        return Some(client_build(err));
    }
    if find::<matrix_sdk::IdParseError>(err).is_some() || find::<url::ParseError>(err).is_some() {
        return Some(Why::Word("invalid input"));
    }
    if let Some(err) = find::<matrix_sdk::reqwest::Error>(err) {
        return Some(network(err));
    }
    if let Some(err) = find::<RefreshTokenError>(err) {
        return Some(token_refresh(err));
    }
    if let Some(err) = find::<OAuthError>(err) {
        return Some(oauth(err));
    }
    if let Some(err) = find::<OAuthDiscoveryError>(err) {
        return Some(discovery(err));
    }
    // (Its text names the person that a chat could not be made with.)
    if let Some(RequestVerificationError::RoomCreation(_)) = find(err) {
        return Some(Why::Word("chat not created"));
    }
    if let Some(err) = find::<timeline::Error>(err) {
        return Some(in_timeline(err));
    }
    // In the browser an SDK error reaches `anyhow` as a copy, which knows what this
    // function made of the original (see `crate::matrix::sdk_error`).
    #[cfg(target_family = "wasm")]
    if let Some(err) = find::<crate::matrix::CopiedError>(err) {
        return Some(err.why());
    }
    if let Some(err) = find::<std::io::Error>(err) {
        return Some(Why::Io(err.kind()));
    }
    if find::<serde_json::Error>(err).is_some() {
        return Some(Why::Word("unreadable data"));
    }
    // A page that failed with the timeline's error says nothing more: its cause, next
    // along the chain, does.
    match find::<PageError>(err) {
        Some(PageError::Panicked { .. }) => return Some(Why::Word("SDK panicked")),
        Some(PageError::TimedOut) => return Some(TIMED_OUT),
        Some(PageError::Timeline(_)) | None => {}
    }
    if let Some(err) = find::<crate::rt::JoinError>(err) {
        return Some(Why::Word(if err.is_panic() {
            "task panicked"
        } else {
            "task cancelled"
        }));
    }
    if find::<crate::rt::Elapsed>(err).is_some() {
        return Some(TIMED_OUT);
    }
    #[cfg(not(target_family = "wasm"))]
    if find::<crate::matrix::PlainHttp>(err).is_some() {
        return Some(PLAIN_HTTP);
    }
    // D-Bus, file watches and the keyring are the terminal's alone.
    #[cfg(not(target_family = "wasm"))]
    if let Some(err) = find::<zbus::Error>(err) {
        return Some(dbus(err));
    }
    #[cfg(not(target_family = "wasm"))]
    if let Some(err) = find::<notify::Error>(err) {
        #[expect(clippy::wildcard_enum_match_arm, reason = "foreign notify::ErrorKind")]
        let why = match &err.kind {
            notify::ErrorKind::Io(err) => Why::Io(err.kind()),
            notify::ErrorKind::PathNotFound => Why::Io(std::io::ErrorKind::NotFound),
            notify::ErrorKind::MaxFilesWatch => Why::Word("too many watched files"),
            _ => Why::Word("file watch"),
        };
        return Some(why);
    }
    #[cfg(not(target_family = "wasm"))]
    if let Some(err) = find::<KeyringError>(err) {
        return Some(Why::Word(match err {
            KeyringError::Unavailable(_) => "keyring unavailable",
            KeyringError::Locked(_) => "keyring locked",
            KeyringError::Failed(_) => "keyring failed",
        }));
    }
    if let Some(err) = find::<image::ImageError>(err) {
        return Some(if let image::ImageError::IoError(err) = err {
            Why::Io(err.kind())
        } else {
            Why::Word("image")
        });
    }
    if find::<toml_edit::TomlError>(err).is_some()
        || find::<crate::theme::ThemeFormatError>(err).is_some()
    {
        return Some(Why::Word("invalid TOML"));
    }
    None
}

fn sdk(err: &matrix_sdk::Error) -> Why {
    use matrix_sdk::Error as E;
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign matrix_sdk::Error")]
    match err {
        E::Http(err) => http(err),
        E::Io(err) => Why::Io(err.kind()),
        E::Timeout => TIMED_OUT,
        E::SerdeJson(_) => Why::Word("unreadable data"),
        E::AuthenticationRequired => Why::Word("not logged in"),
        E::InsufficientData => Why::Word("not enough local data"),
        E::StateStore(err) => store(err),
        E::EventCacheStore(err) => store(err),
        E::MediaStore(err) => store(err),
        E::CryptoStoreError(err) => store(err),
        E::CrossProcessLockError(_) => STORE,
        E::SlidingSync(err) => sliding_sync(err),
        E::OlmError(_)
        | E::MegolmError(_)
        | E::DecryptorError(_)
        | E::SignatureError(_)
        | E::BadCryptoStoreState
        | E::NoOlmMachine => Why::Word("encryption"),
        E::BackupNotEnabled => Why::Word("no key backup"),
        E::Identifier(_) | E::Url(_) | E::UserTagName(_) => Why::Word("invalid input"),
        E::WrongRoomState(_) => Why::Word("wrong room state"),
        E::EventCache(err) => event_cache(err),
        E::SendQueueWedgeError(_) => Why::Word("send queue"),
        E::Media(_) => Why::Word("media"),
        E::OAuth(err) => oauth(err),
        _ => Why::Word("sdk"),
    }
}

/// A store failed. Which part of it the SDK does not tell, and its error holds keys and
/// ids; in the browser the cause is a `DOMException` of IndexedDB, whose name says what
/// kind of failure it was (`QuotaExceededError`, `TransactionInactiveError`), and that
/// is worth knowing.
fn store(err: &dyn fmt::Display) -> Why {
    dom_exception(&err.to_string()).unwrap_or(STORE)
}

/// Any store's failure, when nothing more is known.
const STORE: Why = Why::Word("store");

/// IndexedDB's `DOMException`s, as they are named by the standard (WebIDL, IndexedDB 3.0),
/// and what is shown of each.
const DOM_EXCEPTIONS: [(&str, &str); 19] = [
    ("AbortError", "store: AbortError"),
    ("ConstraintError", "store: ConstraintError"),
    ("DataCloneError", "store: DataCloneError"),
    ("DataError", "store: DataError"),
    ("EncodingError", "store: EncodingError"),
    ("InvalidAccessError", "store: InvalidAccessError"),
    ("InvalidStateError", "store: InvalidStateError"),
    ("NotAllowedError", "store: NotAllowedError"),
    ("NotFoundError", "store: NotFoundError"),
    ("NotReadableError", "store: NotReadableError"),
    ("OperationError", "store: OperationError"),
    ("QuotaExceededError", "store: QuotaExceededError"),
    ("ReadOnlyError", "store: ReadOnlyError"),
    ("SecurityError", "store: SecurityError"),
    ("SyntaxError", "store: SyntaxError"),
    ("TimeoutError", "store: TimeoutError"),
    (
        "TransactionInactiveError",
        "store: TransactionInactiveError",
    ),
    ("UnknownError", "store: UnknownError"),
    ("VersionError", "store: VersionError"),
];

/// The name of the `DOMException` in the text of a store's error. matrix-sdk-indexeddb
/// keeps the exception only as text, the same in all its stores: `DomException <name>
/// (<code>): <message>`, where the message is the browser's own words and may quote
/// what was stored. Only a name the standard has is taken from it, nothing else.
fn dom_exception(text: &str) -> Option<Why> {
    let (_, rest) = text.split_once("DomException ")?;
    let name = rest.split([' ', '(', ':']).next().unwrap_or_default();
    Some(
        DOM_EXCEPTIONS
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(Why::Word("store: DOMException"), |(_, word)| {
                Why::Word(word)
            }),
    )
}

/// The event cache's failures. Its store's in the browser say what failed in their
/// `details`: a `DOMException`'s text, or what matrix-sdk-indexeddb missed.
pub(crate) fn event_cache(err: &EventCacheError) -> Why {
    use EventCacheError as E;
    match err {
        E::Storage(err) => event_cache_store(err),
        E::LockingStorage(_) => STORE,
        E::PaginationError(err) => sdk(err),
        E::InitialPaginationError(err) => paginator(err),
        E::LinkedChunkLoader(_) | E::InvalidLinkedChunkMetadata { .. } => {
            Why::Word("event cache: broken chain")
        }
        E::RoomNotFound { .. }
        | E::ThreadNotFound { .. }
        | E::PinnedEventsNotFound { .. }
        | E::EventFocusedNotFound { .. }
        | E::CacheStateAlreadyExists
        | E::ClientDropped
        | E::UnableToLoadPinnedEvents => Why::Word("event cache"),
    }
}

/// What matrix-sdk-indexeddb says when a chunk of a room's events is not in the store:
/// the event cache holds more in memory than its store does (see `event_cache_failed` in
/// `matrix::mod`).
const ITEM_NOT_FOUND: &str = "item not found";

fn event_cache_store(err: &matrix_sdk_base::event_cache::store::EventCacheStoreError) -> Why {
    use matrix_sdk_base::event_cache::store::EventCacheStoreError as E;
    match err {
        E::Backend(_) => store(err),
        E::InvalidData { details } => {
            dom_exception(details).unwrap_or(if details == ITEM_NOT_FOUND {
                Why::Word("event cache: item not found")
            } else {
                Why::Word("event cache: invalid data")
            })
        }
        E::Codec(_) | E::Serialization(_) => Why::Word("event cache: unreadable data"),
        E::Locked | E::Unencrypted | E::Encryption(_) | E::UnsupportedDatabaseVersion(..) => STORE,
    }
}

/// The sliding sync's own failures; the store and the server's are found as elsewhere.
fn sliding_sync(err: &matrix_sdk::sliding_sync::Error) -> Why {
    use matrix_sdk::sliding_sync::Error as S;
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk::sliding_sync::Error"
    )]
    match err {
        S::BadResponse(_) => UNUSABLE_SYNC_ANSWER,
        S::JoinError { .. } => Why::Word("sync task ended"),
        S::CryptoStoreError(err) => store(err),
        S::InternalChannelIsBroken => Why::Word("sync channel broken"),
        S::UnauthenticatedUser => Why::Word("not logged in"),
        _ => Why::Word("sliding sync"),
    }
}

fn http(err: &HttpError) -> Why {
    use HttpError as H;
    if let Some(err) = err.as_client_api_error() {
        return answer(err);
    }
    if err.as_uiaa_response().is_some() {
        return MORE_IS_ASKED;
    }
    match err {
        H::Reqwest(err) => network(err),
        H::Api(_) => UNREADABLE_ANSWER,
        H::IntoHttp(_) => Why::Word("request not built"),
        H::RefreshToken(err) => token_refresh(err),
        H::Cached(err) => http(err),
    }
}

/// A token that could not be renewed. What became of the request for it is said only if it
/// was led to plain http: a status, say, would be taken for the answer to the request that
/// needed the token (the sync's, in `crate::matrix::sync_retry`).
fn token_refresh(err: &RefreshTokenError) -> Why {
    match err {
        RefreshTokenError::OAuth(err) if kind(&**err) == PLAIN_HTTP => PLAIN_HTTP,
        RefreshTokenError::MatrixAuth(err) if http(err) == PLAIN_HTTP => PLAIN_HTTP,
        RefreshTokenError::OAuth(_)
        | RefreshTokenError::MatrixAuth(_)
        | RefreshTokenError::RefreshTokenRequired => NO_NEW_TOKEN,
    }
}

/// The server's own words stay out; its status and code say what kind of no it was.
fn answer(err: &ServerError) -> Why {
    Why::Http {
        status: err.status_code.as_u16(),
        code: err
            .error_kind()
            .map(|kind| Code::new(kind.errcode().as_str())),
    }
}

/// Whether `err` is a request that was not sent as it would have gone over plain http, or
/// one that an answer sent on to there.
fn led_to_plain_http(err: &matrix_sdk::reqwest::Error) -> bool {
    let not_sent = |err: &matrix_sdk::reqwest::Error| {
        err.is_builder() && err.url().is_some_and(|url| url.scheme() == "http")
    };
    not_sent(err)
        || err
            .source()
            .and_then(|cause| cause.downcast_ref())
            .is_some_and(not_sent)
}

/// The text of a connection error names the address it was for.
fn network(err: &matrix_sdk::reqwest::Error) -> Why {
    if led_to_plain_http(err) {
        return PLAIN_HTTP;
    }
    if let Some(status) = err.status() {
        return Why::Http {
            status: status.as_u16(),
            code: None,
        };
    }
    #[cfg(not(target_family = "wasm"))]
    let connect = err.is_connect();
    // reqwest in the browser (over `fetch`) does not tell a failed connection apart.
    #[cfg(target_family = "wasm")]
    let connect = false;
    if connect && !err.is_timeout() {
        return NO_CONNECTION;
    }
    if err.is_timeout() {
        REQUEST_TIMED_OUT
    } else if err.is_body() || err.is_decode() {
        BROKEN_ANSWER
    } else {
        Why::Network("request failed")
    }
}

/// What the timeline says itself; what it holds of the SDK's is found before ([`sdk_error`]).
fn in_timeline(err: &timeline::Error) -> Why {
    use timeline::{EditError, Error as T, PaginationError, RedactError};
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk_ui::timeline::Error"
    )]
    match err {
        T::Sdk(err) => sdk(err),
        T::EventCacheError(err) | T::PaginationError(PaginationError::EventCache(err)) => {
            event_cache(err)
        }
        T::PaginationError(PaginationError::Pagination(err)) => paginator(err),
        T::PaginationError(_) => Why::Word("pagination"),
        T::SendQueueError(err) => send_queue(err),
        T::EventNotInTimeline(_)
        | T::EditError(EditError::InvalidLocalEchoState)
        | T::RedactError(RedactError::ItemNotFound(_) | RedactError::InvalidLocalEchoState) => {
            NOT_THERE
        }
        _ => Why::Word("timeline"),
    }
}

fn paginator(err: &PaginatorError) -> Why {
    match err {
        PaginatorError::SdkError(err) => sdk(err),
        PaginatorError::EventNotFound(_) => NOT_THERE,
        PaginatorError::InvalidPreviousState { .. } => Why::Word("pagination"),
    }
}

fn send_queue(err: &RoomSendQueueError) -> Why {
    use RoomSendQueueStorageError as S;
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign RoomSendQueueError")]
    match err {
        RoomSendQueueError::RoomNotJoined | RoomSendQueueError::RoomDisappeared => {
            Why::Word("wrong room state")
        }
        RoomSendQueueError::StorageError(S::StateStoreError(err)) => store(err),
        RoomSendQueueError::StorageError(S::EventCacheStoreError(err)) => event_cache_store(err),
        RoomSendQueueError::StorageError(S::MediaStoreError(_) | S::LockError(_)) => STORE,
        _ => Why::Word("send queue"),
    }
}

/// A client could not be made, or the server for it not be found.
fn client_build(err: &ClientBuildError) -> Why {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ClientBuildError")]
    match err {
        ClientBuildError::Http(err) => http(err),
        ClientBuildError::InvalidServerName | ClientBuildError::Url(_) => {
            Why::Word("invalid input")
        }
        ClientBuildError::AutoDiscovery(_) | ClientBuildError::SlidingSyncVersion(_) => {
            Why::Word("no homeserver")
        }
        _ => STORE,
    }
}

/// A login by the browser, and what comes after one. The words of the server that logs in are
/// left out like any other's.
fn oauth(err: &OAuthError) -> Why {
    use OAuthAuthorizationCodeError as A;
    use OAuthClientRegistrationError as C;
    use RequestTokenError as R;
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign OAuthError")]
    match err {
        OAuthError::Discovery(err) => discovery(err),
        OAuthError::ClientRegistration(C::NotSupported) => NOT_OFFERED,
        OAuthError::AuthorizationCode(A::Cancelled) => Why::Word("OAuth: cancelled"),
        OAuthError::ClientRegistration(C::OAuth(R::ServerResponse(said))) => {
            account_service_said(said.error().as_str())
        }
        OAuthError::RefreshToken(R::ServerResponse(said))
        | OAuthError::AuthorizationCode(A::RequestToken(R::ServerResponse(said))) => {
            account_service_said(said.error().as_ref())
        }
        OAuthError::AuthorizationCode(A::Authorization(said)) => {
            account_service_said(said.error().as_str())
        }
        // An answer without an error that the SDK can read. It keeps nothing of its status.
        OAuthError::ClientRegistration(C::OAuth(R::Parse(..) | R::Other(_)) | C::FromJson(_))
        | OAuthError::RefreshToken(R::Parse(..) | R::Other(_))
        | OAuthError::AuthorizationCode(A::RequestToken(R::Parse(..) | R::Other(_))) => {
            UNREADABLE_ANSWER
        }
        // (The request that failed is in these, but not as their cause.)
        OAuthError::ClientRegistration(C::OAuth(R::Request(err)))
        | OAuthError::RefreshToken(R::Request(err))
        | OAuthError::AuthorizationCode(A::RequestToken(R::Request(err))) => login_request(err),
        _ => OAUTH,
    }
}

/// What the error `code` of an answer of the account service says. The service chooses it, and some
/// have a text there: nothing of it is kept.
fn account_service_said(code: &str) -> Why {
    match code {
        // RFC 6749, 4.1.2.1 and 5.2
        "invalid_request"
        | "unauthorized_client"
        | "access_denied"
        | "unsupported_response_type"
        | "invalid_scope"
        | "invalid_client"
        | "invalid_grant"
        | "unsupported_grant_type"
        // RFC 7591, 3.2.2
        | "invalid_redirect_uri"
        | "invalid_client_metadata"
        | "invalid_software_statement"
        | "unapproved_software_statement" => REFUSED_LOGIN,
        "server_error" | "temporarily_unavailable" => LOGIN_TROUBLE,
        _ => LOGIN_ERROR,
    }
}

/// The server could not say where a login by the browser is made. Nobody has asked for a login yet,
/// so none was refused.
fn discovery(err: &OAuthDiscoveryError) -> Why {
    use OAuthDiscoveryError as D;
    match err {
        D::Http(err) => http(err),
        D::NotSupported => NOT_OFFERED,
        D::Json(_) => UNREADABLE_ANSWER,
        D::Validation(_) | D::Url(_) => Why::Word("invalid input"),
        // (The request that failed is in it, but not as its cause.)
        D::Oidc(err) => login_request(err),
        _ => OAUTH,
    }
}

/// A login by the browser failed, and nothing more is known.
const OAUTH: Why = Why::Word("OAuth");
const NOT_OFFERED: Why = Why::Word("OAuth: not offered");
/// The account service said no.
const REFUSED_LOGIN: Why = Why::Word("OAuth: refused");
/// It said that it has a problem of its own.
const LOGIN_TROUBLE: Why = Why::Word("OAuth: server in trouble");
/// It answered with an error that is not known here: whether that is a no, nobody knows.
const LOGIN_ERROR: Why = Why::Word("OAuth: unknown error");

/// A request for a login by the browser that failed itself: why, if one of the causes says so.
fn login_request(err: &(dyn Error + 'static)) -> Why {
    let why = kind(err);
    if why == OTHER { OAUTH } else { why }
}

/// D-Bus errors can carry the bus address and the other side's own words.
#[cfg(not(target_family = "wasm"))]
fn dbus(err: &zbus::Error) -> Why {
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign zbus::Error")]
    match err {
        zbus::Error::InputOutput(err) => Why::Io(err.kind()),
        zbus::Error::MethodError(..) | zbus::Error::FDO(_) => Why::Word("D-Bus error reply"),
        zbus::Error::Address(_) | zbus::Error::Handshake(_) => Why::Word("D-Bus connection"),
        _ => Why::Word("D-Bus"),
    }
}

/// `name(part, part)`, for a hand-written `Debug`: leaves out the parts that are `None`
/// (ids, which only tests ask for), and the parentheses when no part is left.
pub fn shape(name: &str, parts: impl IntoIterator<Item = Option<String>>) -> String {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    if parts.is_empty() {
        name.to_owned()
    } else {
        format!("{name}({})", parts.join(", "))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use anyhow::Context;
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::client::uiaa::UiaaResponse;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
    };

    /// What a log line would show of it, both ways it can be written.
    fn shown(why: Why) -> String {
        format!("{why} {why:?}")
    }

    /// The server said no, in its own words.
    pub(crate) fn refused(status: StatusCode, kind: ErrorKind, said: &str) -> matrix_sdk::Error {
        let answer =
            ErrorBody::Standard(StandardErrorBody::new(kind, said.to_owned())).into_error(status);
        let http = matrix_sdk::HttpError::from(FromHttpResponseError::Server(
            UiaaResponse::MatrixError(answer),
        ));
        matrix_sdk::Error::from(http)
    }

    /// The browser's store failures keep the name of their `DOMException`, and only a name
    /// the standard has; the browser's words and whatever they quote stay out. Natively (no
    /// exception in the text), a store failure is the store's.
    #[test]
    fn a_store_failure_keeps_only_its_dom_exceptions_name() {
        for (text, expected) in [
            (
                "DomException TransactionInactiveError (0): The transaction for !secret:example.org is inactive",
                "store: TransactionInactiveError",
            ),
            (
                "transaction: DomException QuotaExceededError (22): @alice:example.org",
                "store: QuotaExceededError",
            ),
            ("DomException UnknownError(0): ", "store: UnknownError"),
            (
                "DomException @alice:example.org (0): made up",
                "store: DOMException",
            ),
            ("DomException ", "store: DOMException"),
            ("database is locked: /home/alice/store.sqlite3", "store"),
        ] {
            let why = store(&text);
            assert_eq!(why.to_string(), expected, "{text}");
            let shown = shown(why);
            for private in ["alice", "secret", "example.org", "sqlite3", "inactive"] {
                assert!(!shown.contains(private), "{private} in {shown}");
            }
        }
        // Through the SDK's own error, as the sync hands it over.
        let backend = matrix_sdk::StoreError::backend(std::io::Error::other(
            "DomException DataCloneError (25): !secret:example.org",
        ));
        let err = matrix_sdk::Error::StateStore(Box::new(backend));
        assert_eq!(kind(&err).to_string(), "store: DataCloneError");
    }

    /// Who tells the user that the server could not be reached, and who notes it, go by one rule.
    /// A timeout is not known to be either, and a broken answer is an answer.
    #[test]
    fn what_a_failure_says_of_the_server_is_one_of_three_things() {
        use std::io::ErrorKind as K;
        let http = |status| Why::Http { status, code: None };
        let answered = [
            http(200),
            http(401),
            http(404),
            http(429),
            http(500),
            http(502),
            http(504),
            Why::Network("broken answer"),
            Why::Network("the server points to an unencrypted address"),
            Why::Word("unreadable answer"),
            Why::Word("unusable sync answer"),
            Why::Word("authentication needed"),
            Why::Word("OAuth: not offered"),
            Why::Word("OAuth: refused"),
            Why::Word("OAuth: server in trouble"),
            Why::Word("OAuth: unknown error"),
        ];
        let nobody = [
            Why::Network("no connection"),
            Why::Network("request failed"),
            Why::Io(K::ConnectionRefused),
            Why::Io(K::ConnectionReset),
            Why::Io(K::ConnectionAborted),
            Why::Io(K::NotConnected),
            Why::Io(K::HostUnreachable),
            Why::Io(K::NetworkUnreachable),
            Why::Io(K::NetworkDown),
        ];
        let unknown = [
            Why::Network("timed out"),
            Why::Word("timed out"),
            Why::Io(K::NotFound),
            Why::Io(K::StorageFull),
            Why::Io(K::TimedOut),
        ];
        let of = |heard: Heard, all: &[Why]| {
            for why in all {
                assert_eq!(why.heard(), heard, "{why}");
                assert_eq!(why.nobody_was_reached(), heard == Heard::Nobody, "{why}");
                // And what the user reads of it says the same.
                assert_eq!(
                    why.in_words() == NOT_REACHED,
                    heard == Heard::Nobody,
                    "{why}"
                );
            }
        };
        of(Heard::Answered, &answered);
        of(Heard::Nobody, &nobody);
        of(Heard::Unknown, &unknown);

        // Every other word that the program writes out is about this device, or says too little.
        // (Who adds one that the server is heard in puts it into the list above and into `heard`.)
        let listed = [&answered[..], &nobody[..], &unknown[..]].concat();
        let mut others = 0;
        for (name, code) in crate::sources::of_the_program() {
            for (made, network) in [("Why::Word(\"", false), ("Why::Network(\"", true)] {
                for (at, _) in code.match_indices(made) {
                    let word: &'static str = code[at + made.len()..]
                        .split('"')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                        .leak();
                    let why = if network {
                        Why::Network(word)
                    } else {
                        Why::Word(word)
                    };
                    if listed.contains(&why) {
                        continue;
                    }
                    assert!(!network, "{name}: {why} is in none of the three lists");
                    of(Heard::Unknown, &[why]);
                    others += 1;
                }
            }
        }
        assert!(others > 30, "only {others} words were found");
    }

    #[test]
    fn a_timeout_and_a_broken_answer_are_told_by_name() {
        for (why, expected) in [
            (Why::Network("timed out"), "it took too long"),
            (TIMED_OUT, "it took too long"),
            (BROKEN_ANSWER, "the server's answer could not be read"),
            (UNREADABLE_ANSWER, "the server's answer could not be read"),
        ] {
            assert_eq!(why.in_words(), expected, "{why:?}");
        }
    }

    /// What the windows of verification and recovery show of an error is ours, and says what
    /// can be done about it where that is known.
    #[test]
    fn what_the_user_reads_of_an_error_is_in_our_own_words() {
        let http = |status| Why::Http { status, code: None };
        for (why, expected) in [
            (http(403), "the server does not allow it"),
            (http(404), "the server refused"),
            (
                http(429),
                "the server asks to slow down; try again in a moment",
            ),
            (http(502), "the server has a problem; try again later"),
            (
                Why::Network("no connection"),
                "the server could not be reached",
            ),
            (PLAIN_HTTP, "the server points to an unencrypted address"),
            (TIMED_OUT, "it took too long"),
            (STORE, "this device could not read or write what it keeps"),
            (OTHER, "something unexpected went wrong"),
        ] {
            assert_eq!(why.in_words(), expected, "{why}");
        }
        // Also where the SDK wraps its error once more.
        let inner = || matrix_sdk::Error::AuthenticationRequired;
        for err in [
            &RecoveryError::Sdk(inner()) as &(dyn Error + 'static),
            &RecoveryError::SecretStorage(SecretStorageError::Sdk(inner())),
            &RequestVerificationError::Sdk(inner()),
        ] {
            assert_eq!(kind(err).in_words(), "this device is not logged in");
        }
    }

    #[test]
    fn a_sliding_sync_failure_says_which() {
        let err = matrix_sdk::Error::from(matrix_sdk::sliding_sync::Error::BadResponse(
            "no room !secret:example.org".to_owned(),
        ));
        assert_eq!(
            shown(kind(&err)),
            "unusable sync answer Word(\"unusable sync answer\")"
        );
        let err = matrix_sdk::Error::from(matrix_sdk::sliding_sync::Error::VersionIsMissing);
        assert_eq!(kind(&err), Why::Word("sliding sync"));
    }

    /// The browser's errors after one IndexedDB transaction was aborted under the event
    /// cache: first the abort, then on every later
    /// sync the chunk the store never got, or the closed database.
    #[test]
    fn an_event_cache_failure_says_what_its_store_missed() {
        use matrix_sdk::event_cache::EventCacheError;
        use matrix_sdk_base::event_cache::store::EventCacheStoreError;
        let invalid = |details: &str| {
            matrix_sdk::Error::EventCache(Box::new(EventCacheError::Storage(
                EventCacheStoreError::InvalidData {
                    details: details.to_owned(),
                },
            )))
        };
        for (details, expected) in [
            (
                "DomException TransactionInactiveError (0): Failed to store record in an IDBObjectStore: The transaction is inactive or finished.",
                "store: TransactionInactiveError",
            ),
            ("item not found", "event cache: item not found"),
            (
                "DomException InvalidStateError (11): Failed to execute 'transaction' on 'IDBDatabase': The database connection is closing.",
                "store: InvalidStateError",
            ),
            (
                "chunk of !secret:example.org has no id",
                "event cache: invalid data",
            ),
        ] {
            let why = kind(&invalid(details));
            assert_eq!(why.to_string(), expected, "{details}");
            assert!(!shown(why).contains("secret"), "{details}");
        }
        let chain = EventCacheError::InvalidLinkedChunkMetadata {
            details: "!secret:example.org".to_owned(),
        };
        assert_eq!(event_cache(&chain).to_string(), "event cache: broken chain");
        let lost = EventCacheError::RoomNotFound {
            room_id: "!secret:example.org".try_into().unwrap(),
        };
        assert_eq!(event_cache(&lost).to_string(), "event cache");
    }

    #[test]
    fn a_system_error_keeps_its_kind_and_loses_its_path() {
        let err = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "/home/alice/notes/plans.txt: no such file",
        );
        let why = kind(&err);
        assert_eq!(why, Why::Io(std::io::ErrorKind::NotFound));
        assert_eq!(why.to_string(), "io NotFound");
        let text = shown(why);
        assert!(!text.contains("alice") && !text.contains("plans"), "{text}");
    }

    #[test]
    fn a_file_watch_error_keeps_its_kind_and_loses_its_paths_and_words() {
        let folder = std::path::PathBuf::from("/home/alice/.config/matrix-rat/themes");
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "/home/alice");
        for (err, expected) in [
            (
                notify::Error::path_not_found(),
                Why::Io(std::io::ErrorKind::NotFound),
            ),
            (
                notify::Error::io(denied),
                Why::Io(std::io::ErrorKind::PermissionDenied),
            ),
            (
                notify::Error::new(notify::ErrorKind::MaxFilesWatch),
                Why::Word("too many watched files"),
            ),
            (
                notify::Error::generic("cannot watch /home/alice"),
                Why::Word("file watch"),
            ),
            (notify::Error::watch_not_found(), Why::Word("file watch")),
        ] {
            let err = anyhow::Error::from(err.add_path(folder.clone()))
                .context("could not watch /home/alice/.config/matrix-rat");
            let why = kind_any(&err);
            assert_eq!(why, expected);
            let text = shown(why);
            assert!(!text.contains("alice"), "{text}");
        }
    }

    #[test]
    fn a_chain_keeps_what_it_recognises_and_loses_its_context() {
        let err = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "/home/alice/.local/share/matrix-rat/session.json",
        );
        let err = anyhow::Error::from(err)
            .context("could not save the draft of !secret:example.org")
            .context("for @alice:example.org");
        let why = kind_any(&err);
        assert_eq!(why, Why::Io(std::io::ErrorKind::PermissionDenied));
        let text = shown(why);
        for private in ["alice", "secret", "example.org", "session.json", "draft"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }

    #[tokio::test]
    async fn a_timeout_and_a_task_that_gave_no_output_are_named_by_a_word() {
        let late = crate::rt::timeout(std::time::Duration::ZERO, std::future::pending::<()>());
        let err = anyhow::Error::from(late.await.unwrap_err()).context("!secret:example.org");
        assert_eq!(kind_any(&err), TIMED_OUT);
        let task = crate::rt::spawn(std::future::pending::<()>());
        task.abort();
        assert_eq!(kind(&task.await.unwrap_err()), Why::Word("task cancelled"));
    }

    #[test]
    fn a_chain_of_nothing_known_is_other() {
        let err: Result<(), _> = Err(anyhow::anyhow!("no room !secret:example.org"));
        let err = err.context("$event:example.org").unwrap_err();
        let why = kind_any(&err);
        assert_eq!(why, OTHER);
        assert_eq!(shown(why), "other Word(\"other\")");
    }

    #[test]
    fn a_refusal_keeps_its_status_and_code_and_loses_the_servers_words() {
        let err = refused(
            StatusCode::FORBIDDEN,
            ErrorKind::Forbidden,
            "@alice:example.org may not see !secret:example.org",
        );
        let why = kind(&err);
        assert_eq!(why.to_string(), "HTTP 403 M_FORBIDDEN");
        let text = shown(why);
        assert!(
            !text.contains("alice") && !text.contains("secret"),
            "{text}"
        );
        // Wrapped by us, the same.
        let err = anyhow::Error::from(err).context("could not join #secret:example.org");
        assert_eq!(kind_any(&err).to_string(), "HTTP 403 M_FORBIDDEN");
    }

    #[test]
    fn an_answer_without_a_code_keeps_its_status() {
        let answer = ErrorBody::Json(serde_json::json!({ "said": "!secret:example.org" }))
            .into_error(StatusCode::BAD_GATEWAY);
        let err = matrix_sdk::HttpError::from(FromHttpResponseError::Server(
            UiaaResponse::MatrixError(answer),
        ));
        let why = kind(&err);
        assert_eq!(why.to_string(), "HTTP 502");
        assert!(!shown(why).contains("secret"));
    }

    #[test]
    fn a_code_of_odd_shape_is_not_kept() {
        assert_eq!(Code::new("M_NOT_FOUND").as_str(), "M_NOT_FOUND");
        assert_eq!(
            Code::new("ORG.EXAMPLE.MSC1234.CODE").as_str(),
            "ORG.EXAMPLE.MSC1234.CODE"
        );
        for odd in [
            "@alice:example.org",
            "!room:example.org",
            "",
            &"M".repeat(41),
        ] {
            assert_eq!(Code::new(odd).as_str(), "unusual code", "{odd}");
        }
    }

    #[test]
    fn an_sdk_error_without_an_answer_is_named_by_a_word() {
        assert_eq!(kind(&matrix_sdk::Error::Timeout), TIMED_OUT);
        assert_eq!(
            kind(&matrix_sdk::Error::BackupNotEnabled).to_string(),
            "no key backup"
        );
        let err = KeyringError::Unavailable("unix:path=/run/user/1000/bus".into());
        let text = shown(kind(&err));
        assert!(
            text.contains("keyring unavailable") && !text.contains("/run"),
            "{text}"
        );
    }

    /// Where the login is made was all that was asked: that is no login which the server refused.
    #[test]
    fn a_server_that_does_not_say_where_to_log_in_has_refused_no_login() {
        use matrix_sdk::authentication::oauth::error::HttpClientError;
        let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        for (err, word) in [
            (
                RequestTokenError::Other("https://example.org/ says no".to_owned()),
                "OAuth",
            ),
            (
                RequestTokenError::Request(HttpClientError::Io(lost)),
                "io ConnectionReset",
            ),
        ] {
            let err = OAuthDiscoveryError::Oidc(err);
            assert_eq!(kind(&err).to_string(), word);
            assert_eq!(kind(&OAuthError::Discovery(err)).to_string(), word);
        }
        let err = OAuthDiscoveryError::NotSupported;
        assert_eq!(kind(&err).to_string(), "OAuth: not offered");
        assert_eq!(kind(&err).in_words(), "the server does not offer it");
    }

    /// What comes of a login by the browser whose account service answered with the error `code`,
    /// wherever that can happen.
    fn answered_by_the_account_service(code: &str) -> [OAuthError; 4] {
        use OAuthAuthorizationCodeError as A;
        use matrix_sdk::authentication::oauth::error::RequestTokenError::ServerResponse;
        let said = serde_json::json!({ "error": code, "error_description": "for @alice" });
        let token = || ServerResponse(serde_json::from_value(said.clone()).unwrap());
        let page = serde_json::from_value(said.clone()).unwrap();
        let client = ServerResponse(serde_json::from_value(said.clone()).unwrap());
        [
            OAuthError::ClientRegistration(OAuthClientRegistrationError::OAuth(client)),
            OAuthError::RefreshToken(token()),
            OAuthError::AuthorizationCode(A::RequestToken(token())),
            OAuthError::AuthorizationCode(A::Authorization(page)),
        ]
    }

    /// The SDK hands over what the account service said, without the status of its answer.
    #[test]
    fn an_account_service_in_trouble_has_refused_nothing() {
        let trouble = "the server has a problem; try again later";
        let mut wrong = Vec::new();
        for (code, expected) in [
            ("invalid_client_metadata", "the server refused"),
            ("invalid_redirect_uri", "the server refused"),
            ("invalid_client", "the server refused"),
            ("invalid_grant", "the server refused"),
            ("invalid_request", "the server refused"),
            ("server_error", trouble),
            ("temporarily_unavailable", trouble),
            // (The homeserver's own errors have a text there.)
            (
                "Too many requests of @alice:example.org",
                "the server answered with an error",
            ),
        ] {
            for err in answered_by_the_account_service(code) {
                let why = kind(&err);
                if why.in_words() != expected {
                    wrong.push(format!("{code}: {}", why.in_words()));
                }
                assert_eq!(why.heard(), Heard::Answered, "{code}");
                let text = shown(why);
                assert!(!text.contains("alice"), "{text}");
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Nothing of an answer that is no JSON, or of a request that was not made, says that the server
    /// refused.
    #[test]
    fn an_account_service_that_nobody_understood_has_refused_nothing() {
        use OAuthAuthorizationCodeError as A;
        use matrix_sdk::authentication::oauth::error::HttpClientError;
        let unreadable = || RequestTokenError::Other("expected value at line 1".to_owned());
        let none_asked =
            || RequestTokenError::Request(HttpClientError::Other("https://example.org".to_owned()));
        let no_json = serde_json::from_str::<u8>("<html>").unwrap_err();
        let mut wrong = Vec::new();
        for (err, expected) in [
            (
                OAuthClientRegistrationError::OAuth(RequestTokenError::Other("empty".to_owned()))
                    .into(),
                "the server's answer could not be read",
            ),
            (
                OAuthClientRegistrationError::FromJson(no_json).into(),
                "the server's answer could not be read",
            ),
            (
                OAuthError::RefreshToken(unreadable()),
                "the server's answer could not be read",
            ),
            (
                OAuthError::AuthorizationCode(A::RequestToken(unreadable())),
                "the server's answer could not be read",
            ),
            (
                OAuthError::RefreshToken(none_asked()),
                "something unexpected went wrong",
            ),
        ] {
            let why = kind(&err);
            if why.in_words() != expected {
                wrong.push(format!("{why}: {}", why.in_words()));
            }
            assert!(!shown(why).contains("example.org"), "{why}");
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The answer to the request for a new token is not the answer to the one that needed it.
    #[test]
    fn a_token_that_could_not_be_renewed_is_named_by_a_word() {
        use matrix_sdk::authentication::oauth::error::HttpClientError;
        let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let lost = RequestTokenError::Request(HttpClientError::Io(lost));
        let err = RefreshTokenError::OAuth(Arc::new(OAuthError::RefreshToken(lost)));
        assert_eq!(kind(&err).to_string(), "token refresh");
        let err = matrix_sdk::Error::from(matrix_sdk::HttpError::RefreshToken(err));
        assert_eq!(kind(&err).to_string(), "token refresh");
    }
}
