//! Changes of ours to a message (an edit, its deletion, a reaction to it, a vote in the poll that it is)
//! that are shown already, while they still wait in the room's send queue: there is no connection, or
//! something before them could not be sent.
//!
//! The others see the message as it was, for as long as that takes. So it is said next to it.
//! What could not be sent itself is another matter ([`super::Message::failed_change`]).
//!
//! Some of that waits all the same: the server could not be reached, say, and it is tried again by itself
//! ([`TriedAgain`]). At the message it is said to have failed, with the reason. But whoever counts what
//! waits counts it, too ([`Message::is_waiting`], [`Message::changes_waiting`]).

use super::{Message, SendState};

const EDIT: &str = "◌ edit waiting";
const DELETION: &str = "◌ deletion waiting";
const REACTION: &str = "◌ reaction waiting";
const VOTE: &str = "◌ vote waiting";

/// Which changes of ours to a message wait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ChangesWaiting {
    pub edit: bool,
    pub deletion: bool,
    pub reaction: bool,
    pub vote: bool,
}

impl ChangesWaiting {
    /// Those that are in one of the two.
    fn or(self, other: Self) -> Self {
        Self {
            edit: self.edit || other.edit,
            deletion: self.deletion || other.deletion,
            reaction: self.reaction || other.reaction,
            vote: self.vote || other.vote,
        }
    }

    /// What is said of them, each by itself.
    pub fn labels(self) -> impl Iterator<Item = &'static str> {
        let all = [
            (self.edit, EDIT),
            (self.deletion, DELETION),
            (self.reaction, REACTION),
            (self.vote, VOTE),
        ];
        let waiting = all.into_iter().filter(|(waits, _)| *waits);
        waiting.map(|(_, label)| label)
    }

    /// Whether `words` are one of these labels.
    pub fn is_label(words: &str) -> bool {
        [EDIT, DELETION, REACTION, VOTE].contains(&words)
    }
}

/// What failed of a message of ours, or of our changes to a message, and is tried again by itself.
///
/// (No vote is in it. Of a vote the timeline does not say how far it is, so the only ones that are known to
/// have failed are those that the server refused for good. Any other is just said to wait.)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TriedAgain {
    pub message: bool,
    pub changes: ChangesWaiting,
}

impl Message {
    /// Whether it is a message of ours that waits, also after a try that failed.
    pub fn is_waiting(&self) -> bool {
        self.held || self.tried_again.message
    }

    /// Whether something of it could not be sent ([`Self::failed_any`]) and is not tried again by itself: the
    /// user decides about it.
    pub fn failed_for_good(&self) -> bool {
        let TriedAgain { message, changes } = self.tried_again;
        let for_good = |failed: bool, again: bool| failed && !again;
        for_good(self.state == SendState::Failed, message)
            || for_good(self.edit_error.is_some(), changes.edit)
            || for_good(self.delete_error.is_some(), changes.deletion)
            || for_good(self.reactions.iter().any(|it| it.failed), changes.reaction)
            || self.vote_error.is_some()
    }

    /// How many changes of ours to it wait, also after a try that failed: one of each kind at most.
    pub fn changes_waiting(&self) -> usize {
        self.waits.or(self.tried_again.changes).labels().count()
    }
}
