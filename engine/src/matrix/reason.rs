//! Why something failed, in words for the user.
//!
//! The text of a library's error is written for whoever programs with the library ("error sending
//! request", "Local cache doesn't contain all necessary data to perform the action."). It does not
//! say what the user can do, and may name rooms, addresses and files. So it never goes into a
//! sentence: whoever tells the user of an error asks here for the reason.
//!
//! - [`explain`] has it for one error of a library.
//! - [`explain_any`] has it for an [`anyhow::Error`], which often holds sentences of ours as well,
//!   from the outermost to the cause. Those stay as they are, and the first error of a library ends
//!   the row.
//! - [`of_push_rules`] has it for a change of the notification rules, of which the SDK says little.
//!
//! What a server says when it refuses something is the one text of others that is passed on: it can
//! tell more than we know ("You are not invited"). It is made safe and short before. Everything else
//! is said by [`Why::in_words`], from the same few kinds that the log gets (`crate::logsafe`).
//!
//! [`Why::in_words`]: crate::logsafe::Why::in_words

use std::error::Error;

use matrix_sdk::ruma::api::error::{Error as ServerError, ErrorBody, ErrorKind};
use matrix_sdk::{HttpError, NotificationSettingsError, RefreshTokenError};

use super::paging::PageError;
use super::reach::Reach;
use super::requests;
use crate::logsafe::{self, Heard, Why};
use crate::text::{sanitize_line, truncate};

/// The longest piece of a server's own words that is passed on to the user.
const SERVER_TEXT: usize = 160;

/// Why `err`, an error of a library, came: what stands after "Could not …: ".
pub(super) fn explain(err: &(dyn Error + 'static)) -> String {
    let request = logsafe::request(err);
    if let Some(answer) = request.and_then(HttpError::as_client_api_error)
        && let Some(kind) = answer.error_kind()
    {
        return refusal(kind, server_text(answer), logsafe::kind(err));
    }
    let why = kind(err);
    if why.timed_out() {
        requests::TOO_SLOW.to_owned()
    } else {
        why.in_words().to_owned()
    }
}

/// The same for an error that sentences of ours may stand before: "could not open the room's
/// messages: the server could not be reached".
pub(super) fn explain_any(err: &anyhow::Error) -> String {
    let mut told = String::new();
    for link in err.chain() {
        let reason = instead_of(link);
        if !told.is_empty() {
            told.push_str(": ");
        }
        match reason {
            Some(reason) => {
                told.push_str(&reason);
                break;
            }
            None => told.push_str(&link.to_string()),
        }
    }
    told
}

/// Whether `err`, an error of a library, came because nobody was there to ask.
pub(super) fn nobody_was_reached(err: &(dyn Error + 'static)) -> bool {
    heard(err) == Heard::Nobody
}

/// What `err`, an error of a library, says of the server ([`Why::heard`]). Where a new token was
/// wanted first, it is the request for that one which was answered or not.
pub(super) fn heard(err: &(dyn Error + 'static)) -> Heard {
    match logsafe::request(err) {
        Some(HttpError::RefreshToken(err)) => renewal(err).map_or(Heard::Unknown, Why::heard),
        _ => logsafe::kind(err).heard(),
    }
}

/// What `err` is told by. Where the request for a new token got no answer, or was led to plain http,
/// that is the reason, and not that there is no new token. What else became of that request would be
/// taken for the answer to the one that needed the token.
fn kind(err: &(dyn Error + 'static)) -> Why {
    let Some(HttpError::RefreshToken(err)) = logsafe::request(err) else {
        return logsafe::kind(err);
    };
    match renewal(err) {
        Some(why) if why.nobody_was_reached() || why.timed_out() || why == logsafe::PLAIN_HTTP => {
            why
        }
        Some(_) | None => logsafe::NO_NEW_TOKEN,
    }
}

/// Why a change of the account's notification rules failed. The SDK's error names the step and drops
/// what the request failed with, so nothing in it tells a refusal from a server that nobody reached.
/// What is known besides is whether the sync reaches the server (`reach`). Where it does, or has not
/// noticed yet that it does not, both are said. (The other way round, for the moment in which the
/// network is back and the sync has not asked again, a refusal is told as a server not reached.)
pub(super) fn of_push_rules(err: &NotificationSettingsError, reach: &Reach) -> &'static str {
    match err {
        NotificationSettingsError::UnableToAddPushRule
        | NotificationSettingsError::UnableToRemovePushRule
        | NotificationSettingsError::UnableToUpdatePushRule
        | NotificationSettingsError::UnableToSavePushRules => {
            if reach.is_lost() {
                logsafe::NOT_REACHED
            } else {
                "the server did not answer or did not take it; try again in a moment"
            }
        }
        // (Found out here, before the server is asked. Both hold the name of a rule.)
        NotificationSettingsError::RuleNotFound(_) => "the rule for it is not there any more",
        NotificationSettingsError::InvalidParameter(_) => "the rule for it is not valid",
    }
}

/// What stands for `err` alone, without its causes, if it is a library's; `None` if its own text is
/// for the user. (One of a type that `crate::logsafe` does not know counts as ours: a sentence that
/// was made into an error has no type to know it by.)
pub(super) fn instead_of(err: &(dyn Error + 'static)) -> Option<String> {
    // In the browser some errors come as copies, which were asked when they were made.
    #[cfg(target_family = "wasm")]
    if let Some(copy) = err.downcast_ref::<super::CopiedError>() {
        return copy.instead().map(str::to_owned);
    }
    if let Some(page) = err.downcast_ref::<PageError>() {
        return match page {
            PageError::Timeline(err) => Some(explain(err)),
            PageError::Panicked { .. } | PageError::TimedOut => None,
        };
    }
    // The words of the system say what is wrong with a file: no space left, permission denied.
    let ours = err.is::<std::io::Error>();
    #[cfg(not(target_family = "wasm"))]
    let ours = ours || err.is::<super::PlainHttp>() || err.is::<super::KeyringError>();
    (!ours && logsafe::knows(err)).then(|| explain(err))
}

/// Why there is no new token, if one was asked for.
fn renewal(err: &RefreshTokenError) -> Option<Why> {
    match err {
        RefreshTokenError::MatrixAuth(err) => Some(logsafe::kind(&**err)),
        RefreshTokenError::OAuth(err) => Some(logsafe::kind(&**err)),
        RefreshTokenError::RefreshTokenRequired => None,
    }
}

/// The server's own words, made safe and short.
fn server_text(answer: &ServerError) -> Option<String> {
    let ErrorBody::Standard(body) = &answer.body else {
        return None;
    };
    let text = sanitize_line(body.message.trim());
    (!text.is_empty()).then(|| truncate(&text, SERVER_TEXT))
}

/// What it means that the server answered with `kind`. `said`: its own words; `why`: what is known
/// by the status, which may be that it did not even get to a refusal.
fn refusal(kind: &ErrorKind, said: Option<String>, why: Why) -> String {
    let with = |ours: &str| match &said {
        Some(said) => format!("{ours} ({said})"),
        None => ours.to_owned(),
    };
    #[expect(clippy::wildcard_enum_match_arm, reason = "foreign ruma ErrorKind")]
    match kind {
        ErrorKind::NotFound => with("not found"),
        ErrorKind::Forbidden
        | ErrorKind::UnableToAuthorizeJoin
        | ErrorKind::UnableToGrantJoin
        | ErrorKind::GuestAccessForbidden
        | ErrorKind::InviteBlocked => with("not allowed"),
        ErrorKind::LimitExceeded(_) => {
            "the server asks to slow down; try again in a moment".to_owned()
        }
        ErrorKind::RoomInUse => "that address is already taken".to_owned(),
        ErrorKind::BadAlias | ErrorKind::InvalidParam | ErrorKind::BadJson => {
            with("the server did not accept it")
        }
        _ => said.unwrap_or_else(|| {
            let ours = if why.is_refusal() {
                "the server refused"
            } else {
                why.in_words()
            };
            ours.to_owned()
        }),
    }
}

#[cfg(test)]
pub(super) mod tests;
