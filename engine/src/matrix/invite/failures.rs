//! What the user is told when an invitation failed.
//!
//! The SDK returns one kind of error for all the steps of an invitation with past messages.
//! [`stopped_at`] finds out which step it was, as far as that can be told, and [`may_be_done`]
//! whether the server may have done it all the same. [`not_shared`] puts it into words: whether the
//! person is invited, whether the keys may be out, and what can be done now. No more is claimed
//! than is known.

use matrix_sdk::HttpError;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk_base::crypto::{OlmError, SessionRecipientCollectionError};

use super::PastShared;
use super::doubts::Doubt;
use crate::matrix::reason::explain;

/// Said with an invitation that the server refused after the past was shared. (They cannot
/// get the messages themselves without being in the room.)
const KEYS_OUT: &str = "Their devices may already have the keys to past messages.";

/// The same, where the person's identity changed right before the keys were sent.
const KEYS_OUT_CHANGED: &str = "Their devices may already have the keys to past messages, and \
                                their identity changed while these were sent: ask them whether \
                                they reset it.";

/// The same, where it is not known which of the two failed: the invitation may go through
/// without the past, but that does not take back what is out.
const KEYS_OUT_AGAIN: &str = "Their devices may already have the keys to past messages, which \
                              cannot be taken back. Try again, with sharing or without.";

/// What the user did to have someone invited, for the words about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::matrix) enum Asked {
    /// They invited them.
    Invite,
    /// They accepted their request to join: the same thing for the server.
    Accept,
}

impl Asked {
    /// Names it in "could not ..."; whom it was about is for the user alone, not for a log.
    pub(in crate::matrix) fn what(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Accept => "accept that join request",
        }
    }

    /// It is still to be decided.
    fn not_yet(self, user: &UserId) -> String {
        match self {
            Self::Invite => "Not invited yet.".to_owned(),
            Self::Accept => format!("{} is not let in yet.", named(user)),
        }
    }

    /// It failed: the start of a sentence.
    fn not(self, user: &UserId) -> String {
        match self {
            Self::Invite => "Not invited".to_owned(),
            Self::Accept => format!("{} was not let in", named(user)),
        }
    }

    /// The server did not say whether it was done: the start of a sentence. `past`: and with
    /// it the sharing of past messages.
    fn maybe(self, user: &UserId, past: bool) -> String {
        let done = match self {
            Self::Invite => "the invitation went out".to_owned(),
            Self::Accept => format!("{} was let in", named(user)),
        };
        let past = if past { " with the past messages" } else { "" };
        format!("It is not known whether {done}{past}")
    }
}

/// A person in a text for the user.
fn named(user: &UserId) -> String {
    crate::text::sanitize_line(user.as_str())
}

/// Why someone was not invited.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteFailed {
    /// In words for the user. (All of them are [`Self::told`].)
    pub text: String,
    /// Only the room's member list says what became of it.
    pub look: bool,
    /// It was, or may have been, the sharing of past messages that failed: without them
    /// the invitation may go through.
    pub sharing: bool,
    /// It was stopped, because there is this to say first, and the user was not told yet.
    pub doubt: Option<Doubt>,
    /// The user has to decide something, or something may have gone out all the same: that is
    /// too much for a note that is gone after a moment.
    pub to_be_read: bool,
}

/// Hand-written: the text can hold a server's words.
impl std::fmt::Debug for InviteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "InviteFailed(sharing: {}", self.sharing)?;
        if let Some(doubt) = &self.doubt {
            write!(f, ", {doubt:?}")?;
        }
        f.write_str(")")
    }
}

impl InviteFailed {
    #[cfg(test)]
    pub fn for_test(text: &str) -> Self {
        Self::itself(text.to_owned())
    }

    /// The invitation itself failed, or never got as far as the past messages.
    pub(in crate::matrix) fn itself(text: String) -> Self {
        Self {
            text,
            look: false,
            sharing: false,
            doubt: None,
            to_be_read: false,
        }
    }

    /// All that there is to say to the user, whose key for the room's info is `key`.
    pub fn told(&self, key: Option<&str>) -> String {
        let text = &self.text;
        match (self.look, key) {
            (false, _) => text.clone(),
            (true, Some(key)) => {
                format!("{text} Open Room info ({key}) and check the member list.")
            }
            (true, None) => format!("{text} Open Room info and check the member list."),
        }
    }

    /// It was stopped: the user has to hear of `doubt` first, and of what became of the
    /// `invitation`.
    pub(super) fn doubtful(
        doubt: Doubt,
        invitation: Invitation,
        asked: Asked,
        user: &UserId,
    ) -> Self {
        let text = match invitation {
            Invitation::None => format!("{} {}", doubt.reason(), asked.not_yet(user)),
            Invitation::Earlier => doubt.reason().to_owned(),
            Invitation::Unknown => format!("{} {}.", doubt.headline(), asked.maybe(user, true)),
        };
        Self {
            text,
            look: invitation == Invitation::Unknown,
            sharing: true,
            doubt: Some(doubt),
            to_be_read: true,
        }
    }

    /// The server did not say whether it was done, and `why` it did not. `out`: what there is
    /// to say of the keys to past messages.
    pub(super) fn unknown(asked: Asked, user: &UserId, why: &str, out: Option<&str>) -> Self {
        let maybe = asked.maybe(user, false);
        let mut text = format!("{maybe} ({why}).");
        if let Some(out) = out {
            text = format!("{text} {out}");
        }
        Self {
            look: true,
            to_be_read: true,
            ..Self::itself(text)
        }
    }
}

/// What is known of an invitation that was stopped, or that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Invitation {
    /// It did not go out.
    None,
    /// The person was invited before it, or in the room: it changes nothing for them, and
    /// "not invited" would not be true.
    Earlier,
    /// The server did not say whether it went out.
    Unknown,
}

/// What to say of them after the invitation failed, if they went to anyone.
fn keys_out(shared: PastShared) -> Option<&'static str> {
    match shared {
        PastShared::NoVerifiedDevice => None,
        PastShared::Changed => Some(KEYS_OUT_CHANGED),
        PastShared::Given | PastShared::Unsure | PastShared::No => Some(KEYS_OUT),
    }
}

/// Which part of an invitation with past messages failed, as far as its error tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stopped {
    /// What comes before the keys are sent.
    Before,
    /// Sending them: some may have arrived. The invitation was not sent.
    Keys,
    /// The invitation, after the keys were sent.
    Invitation,
    /// One of these.
    Somewhere,
}

/// The SDK returns one kind of error for all the steps. The invitation is a single
/// request, so an error that is not a request's is of the sharing; one that never got an
/// answer names its address; and of what a server answers, some is said of one step only.
pub(super) fn stopped_at(err: &matrix_sdk::Error) -> Stopped {
    let matrix_sdk::Error::Http(http) = err else {
        return Stopped::Before;
    };
    if let HttpError::Reqwest(unanswered) = &**http {
        return match unanswered.url() {
            Some(url) if url.path().ends_with("/invite") => Stopped::Invitation,
            Some(url) if url.path().contains("/sendToDevice/") => Stopped::Keys,
            Some(_) => Stopped::Before,
            None => Stopped::Somewhere,
        };
    }
    match err.client_api_error_kind() {
        // What a server says to an invitation it does not allow. (It can say the first to
        // an upload too; its own words, which are shown, tell.)
        Some(
            ErrorKind::Forbidden
            | ErrorKind::InviteBlocked
            | ErrorKind::BadState
            | ErrorKind::UnsupportedRoomVersion
            | ErrorKind::IncompatibleRoomVersion(_),
        ) => Stopped::Invitation,
        // The file with the keys, and the backup they come from.
        Some(ErrorKind::TooLarge | ErrorKind::WrongRoomKeysVersion(_)) => Stopped::Before,
        Some(_) | None => Stopped::Somewhere,
    }
}

/// Whether the server may have done what it was asked for although it ended with `err`: no
/// answer came, or none that can be read, or one that says that something went wrong there.
pub(super) fn may_be_done(err: &matrix_sdk::Error) -> bool {
    let matrix_sdk::Error::Http(http) = err else {
        return false;
    };
    match &**http {
        HttpError::Reqwest(_) => true,
        HttpError::Api(_) => match http.as_ruma_api_error() {
            Some(_) => http
                .as_client_api_error()
                .is_some_and(|said| said.status_code.is_server_error()),
            None => true,
        },
        HttpError::IntoHttp(_) | HttpError::RefreshToken(_) | HttpError::Cached(_) => false,
    }
}

/// Why something failed, without the full stop that a server's words may bring along.
pub(super) fn without_stop(why: &str) -> &str {
    why.trim_end_matches('.')
}

/// What the user is told when an invitation with past messages failed with `err`.
/// `invitation`: what is known of it by now. `shared`: what became of the keys, if they were
/// on their way.
pub(super) fn not_shared(
    asked: Asked,
    user: &UserId,
    err: &matrix_sdk::Error,
    invitation: Invitation,
    shared: Option<PastShared>,
) -> InviteFailed {
    let what = asked.what();
    tracing::warn!(why = %crate::logsafe::kind(err), "could not {what} with past messages");
    let (why, instead) = if is_lapsed_verification(err) {
        (
            "their identity or yours changed since you verified them".to_owned(),
            "Verify them again or withdraw the verification in their User info",
        )
    } else {
        (explain(err), "Try again")
    };
    let why = without_stop(&why);
    let out = shared.and_then(keys_out);
    if invitation == Invitation::Unknown {
        return InviteFailed::unknown(asked, user, why, out);
    }
    // Without the past it would fail in the same way.
    if stopped_at(err) == Stopped::Invitation {
        let text = format!("Could not {what}: {why}");
        return InviteFailed {
            to_be_read: out.is_some(),
            ..InviteFailed::itself(match out {
                Some(out) => format!("{text}. {out}"),
                None => text,
            })
        };
    }
    let not = asked.not(user);
    let text = match (invitation, shared) {
        // They are invited, or in the room: without sharing there is nothing left to do.
        (Invitation::Earlier, _) => match out {
            // The keys were not on their way yet, or there was no device to send them to.
            None => format!("Past messages could not be shared: {why}. {instead}."),
            Some(KEYS_OUT) => {
                format!("It is not known whether past messages were shared: {why}. {instead}.")
            }
            Some(out) => {
                format!("It is not known whether past messages were shared: {why}. {out}")
            }
        },
        (Invitation::None | Invitation::Unknown, None) => format!(
            "{not}. Past messages could not be shared: {why}. {instead}, or turn sharing off."
        ),
        (Invitation::None | Invitation::Unknown, Some(_)) => match out {
            None => format!("{not}: {why}. {instead}, or turn sharing off."),
            Some(KEYS_OUT) => format!("{not}: {why}. {KEYS_OUT_AGAIN}"),
            Some(out) => format!("{not}: {why}. {out}"),
        },
    };
    InviteFailed {
        text,
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: out.is_some(),
    }
}

/// Whether the keys were kept back because the user had verified the invited person and that
/// no longer holds: either of the two has another identity now, and the error does not say
/// which.
fn is_lapsed_verification(err: &matrix_sdk::Error) -> bool {
    matches!(
        err,
        matrix_sdk::Error::OlmError(olm) if matches!(
            &**olm,
            OlmError::SessionRecipientCollectionError(
                SessionRecipientCollectionError::VerifiedUserChangedIdentity(_)
            )
        )
    )
}

#[cfg(test)]
mod tests;
