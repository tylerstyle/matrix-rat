//! An edit of ours that was refused, laid over the message that it was for. So the user sees what would be
//! sent again or thrown away. The timeline of the SDK shows most of them by itself; this is for one that it
//! does not know of (`matrix::held_up::refused` says which those are).
//!
//! What the edit says comes from the send queue, but it takes the same way as what a server says: through
//! [`say`], with its bounds. As in the timeline, a message with words takes other words and a poll another
//! poll, and nothing else.
//!
//! A poll that waits to be sent and was changed takes the same way ([`lay_poll_over`]).

use std::collections::HashSet;

use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::unstable_start::{
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::room::message::{Relation, RoomMessageEventContentWithoutRelation};
use matrix_sdk::ruma::html::{HtmlSanitizerMode, RemoveReplyFallback};
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk_ui::timeline::TimelineDetails;

use super::{Poll, Says, say};
use crate::model::{Message, MsgKind, PollInfo};

/// Has `message` say what `edit`, an event as it is sent, changes it into. A message that is deleted stays
/// so.
pub(in crate::matrix) fn lay_over(
    message: &mut Message,
    edit: AnyMessageLikeEventContent,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    if message.kind == MsgKind::Redacted {
        return;
    }
    let changed = match (edit, &message.poll) {
        (AnyMessageLikeEventContent::RoomMessage(edit), None) => match edit.relates_to {
            Some(Relation::Replacement(edit)) => {
                with_words(message.clone(), edit.new_content, own, ignored)
            }
            _ => None,
        },
        (
            AnyMessageLikeEventContent::UnstablePollStart(
                UnstablePollStartEventContent::Replacement(edit),
            ),
            Some(before),
        ) => {
            let new = edit.relates_to.new_content.poll_start;
            with_poll(message.clone(), before, new, true, own, ignored)
        }
        _ => None,
    };
    if let Some(changed) = changed {
        *message = changed;
    }
}

/// Has `message`, a poll of ours that the server does not have yet, say what it was changed into. (Nobody
/// has seen it as it was, so it does not count as edited.)
pub(in crate::matrix) fn lay_poll_over(
    message: &mut Message,
    new: UnstablePollStartContentBlock,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    if let Some(before) = &message.poll
        && let Some(changed) = with_poll(message.clone(), before, new, false, own, ignored)
    {
        *message = changed;
    }
}

fn with_words(
    message: Message,
    mut new: RoomMessageEventContentWithoutRelation,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Message> {
    // As the timeline does with every edit.
    let mode = HtmlSanitizerMode::Compat;
    new.msgtype.sanitize(mode, RemoveReplyFallback::No);
    // Nothing of what it was: only what the edit has is put in.
    let bare = Message {
        kind: MsgKind::Text,
        html: None,
        image: None,
        file: None,
        utd: None,
        ..message
    };
    let says = Says::Message {
        content: &new.msgtype,
        mentions: new.mentions.as_ref(),
        edited: true,
        sent: None,
    };
    say(bare, says, own, &TimelineDetails::Unavailable, own, ignored)
}

/// Whoever has voted, as `before` says, has voted for an answer with the same id.
fn with_poll(
    message: Message,
    before: &PollInfo,
    new: UnstablePollStartContentBlock,
    edited: bool,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) -> Option<Message> {
    let answers = new.answers.iter();
    let poll = Poll {
        question: new.question.text.clone(),
        disclosed: matches!(new.kind, PollKind::Disclosed),
        max_selections: new.max_selections.into(),
        answers: answers.map(|it| (it.id.clone(), it.text.clone())).collect(),
        // They are counted already in `before`.
        votes: Default::default(),
        ended: before.ended,
        edited,
        editable: before.editable,
    };
    let profile = TimelineDetails::Unavailable;
    let mut message = say(message, Says::Poll(poll), own, &profile, own, ignored)?;
    if let Some(poll) = &mut message.poll {
        for answer in &mut poll.answers {
            let mut were = before.answers.iter();
            if let Some(was) = were.find(|was| was.id == answer.id) {
                (answer.votes, answer.own) = (was.votes, was.own);
            }
        }
        let votes = poll.answers.iter().map(|answer| answer.votes);
        poll.total_voters = before.total_voters.min(votes.fold(0, u32::saturating_add));
    }
    Some(message)
}

#[cfg(test)]
mod tests;
