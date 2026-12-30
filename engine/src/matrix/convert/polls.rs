//! A poll with its votes, as the chat shows it. Somebody else made it: long texts and too many answers
//! are cut. Sending polls and votes is in `matrix/rooms/polls.rs`.

use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk_ui::timeline::PollState;

use crate::model::Message;
use crate::text::sanitize_line;

/// A poll with its votes.
pub(in crate::matrix) struct Poll {
    pub(in crate::matrix) question: String,
    /// Whether the counts are shown while it is open.
    pub(in crate::matrix) disclosed: bool,
    pub(in crate::matrix) max_selections: u64,
    /// Each with its id and its text.
    pub(in crate::matrix) answers: Vec<(String, String)>,
    /// Who chose each answer, by its id.
    pub(in crate::matrix) votes: HashMap<String, Vec<OwnedUserId>>,
    pub(in crate::matrix) ended: bool,
    pub(in crate::matrix) edited: bool,
    /// Whether it can still be edited here: known in the chat alone.
    pub(in crate::matrix) editable: bool,
}

impl Poll {
    pub(super) fn of(poll: &PollState, editable: bool) -> Self {
        let results = poll.results();
        Self {
            question: results.question,
            disclosed: matches!(results.kind, PollKind::Disclosed),
            max_selections: results.max_selections,
            answers: results
                .answers
                .into_iter()
                .map(|answer| (answer.id, answer.text))
                .collect(),
            votes: results.votes,
            ended: results.end_time.is_some(),
            edited: results.has_been_edited,
            editable,
        }
    }
}

pub(in crate::matrix) fn convert_poll(
    message: &mut Message,
    poll: Poll,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
) {
    // A poll is somebody else's event: more answers than a poll may have are dropped,
    // as are answers whose id is no id, and long texts are cut.
    const TEXT_CHARS: usize = 600;
    const ID_BYTES: usize = 255;
    let cut = |text: &str| -> String {
        sanitize_line(text.trim())
            .chars()
            .take(TEXT_CHARS)
            .collect()
    };
    let question = cut(&poll.question);
    let mut voters: HashSet<&UserId> = HashSet::new();
    let answers: Vec<crate::model::PollAnswer> = poll
        .answers
        .into_iter()
        .filter(|(id, _)| !id.is_empty() && id.len() <= ID_BYTES)
        .take(crate::modal::MAX_POLL_ANSWERS)
        .map(|(id, text)| {
            let mut votes = 0u32;
            let mut own_voted = false;
            if let Some(list) = poll.votes.get(&id) {
                for uid in list {
                    if ignored.contains(uid) {
                        continue;
                    }
                    votes = votes.saturating_add(1);
                    if uid == own {
                        own_voted = true;
                    }
                    voters.insert(uid);
                }
            }
            crate::model::PollAnswer {
                id,
                text: cut(&text),
                votes,
                own: own_voted,
            }
        })
        .collect();

    // Never include vote counts or voter totals in the plain-text fallback body so
    // undisclosed polls cannot leak results through search, quotes or plain rendering.
    let options: Vec<&str> = answers
        .iter()
        .map(|a| a.text.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    message.body = if options.is_empty() {
        format!("📊 {question}")
    } else {
        format!("📊 {question} ({})", options.join(" / "))
    };
    message.edited |= poll.edited;
    message.poll = Some(crate::model::PollInfo {
        question,
        disclosed: poll.disclosed,
        max_selections: poll.max_selections,
        answers,
        total_voters: voters.len() as u32,
        ended: poll.ended,
        editable: poll.editable && !poll.ended,
    });
}

#[cfg(test)]
mod tests;
