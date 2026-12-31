//! A deleted message: who deleted it and why, as far as the server's copy of the event says.

use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk_ui::timeline::EventTimelineItem;

use crate::model::Deletion;
use crate::text::sanitize_line;

/// Who deleted a deleted event (see [`deleter`]).
#[derive(Debug, PartialEq, Eq)]
pub(in crate::matrix) enum Deleter {
    /// Its sender, or someone not known.
    Sender,
    /// We did, someone else's event.
    Us,
    /// Someone else did.
    Other(OwnedUserId),
}

impl Deleter {
    /// Who `by` is for an event of `sender`, as `own` sees it.
    pub(in crate::matrix) fn of(by: Option<&UserId>, sender: &UserId, own: &UserId) -> Self {
        match by {
            Some(user) if user == sender => Self::Sender,
            Some(user) if user == own => Self::Us,
            Some(user) => Self::Other(user.to_owned()),
            None => Self::Sender,
        }
    }
}

/// Whether `event` is deleted for all. A deletion of ours that waits, or was refused, is shown at the
/// event, where the user can still decide about it.
pub(in crate::matrix) fn is_gone(event: &EventTimelineItem) -> bool {
    event.content().is_redacted() && event.redaction_send_state().is_none()
}

/// Who deleted `event`, which is deleted. While a deletion of ours is on its way, it
/// is ours. Otherwise the server's copy says ([`redacted_because`]; the SDK keeps only the
/// reason, see `redaction_reason`). Where it does not say (some servers; a deletion that has
/// just come in, before the event cache's copy), it counts as the sender's.
pub(in crate::matrix) fn deleter(event: &EventTimelineItem, own: &UserId) -> Deleter {
    if event.redaction_send_state().is_some() {
        return if event.sender() == own {
            Deleter::Sender
        } else {
            Deleter::Us
        };
    }
    let said = event.original_json().map(redacted_because);
    let by = said.as_ref().and_then(|said| said.by.as_deref());
    Deleter::of(by, event.sender(), own)
}

/// What a deletion says: who deleted the event, and why. No `Debug`: neither is for a log.
#[derive(Clone, Default)]
pub(in crate::matrix) struct Because {
    pub(in crate::matrix) by: Option<OwnedUserId>,
    /// As it was written (see [`deletion_reason`]).
    pub(in crate::matrix) reason: Option<String>,
}

/// What the deletion of `event` says, which a deleted event carries in
/// `unsigned.redacted_because`; nothing where it does not.
pub(in crate::matrix) fn redacted_because(event: &Raw<AnySyncTimelineEvent>) -> Because {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        redacted_because: Option<Redaction>,
    }
    #[derive(serde::Deserialize)]
    struct Redaction {
        sender: Option<OwnedUserId>,
        // Anything: a strange one takes nothing from who it was.
        content: Option<serde_json::Value>,
    }
    let redaction = event
        .get_field::<Unsigned>("unsigned")
        .ok()
        .flatten()
        .and_then(|unsigned| unsigned.redacted_because);
    let Some(redaction) = redaction else {
        return Because::default();
    };
    Because {
        by: redaction.sender,
        reason: redaction
            .content
            .as_ref()
            .and_then(|content| content.get("reason")?.as_str())
            .map(str::to_owned),
    }
}

/// The reason given for a deletion, made safe for one line: no control characters, no
/// direction overrides, one space where there were several, at most
/// [`Deletion::REASON_MAX`] columns. `None` for one that shows nothing.
pub(super) fn deletion_reason(reason: Option<&str>) -> Option<String> {
    let line = sanitize_line(reason?);
    let line = line
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if crate::text::is_blank(&line) {
        return None;
    }
    Some(crate::text::truncate(&line, Deletion::REASON_MAX))
}
