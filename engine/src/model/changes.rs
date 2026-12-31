//! Changes of ours to a message (an edit, its deletion, a reaction to it) that are shown already,
//! while they still wait in the room's send queue: there is no connection, or something before them
//! could not be sent.
//!
//! The others see the message as it was, for as long as that takes. So it is said next to it.
//! What could not be sent itself is another matter ([`super::Message::failed_change`]).

const EDIT: &str = "◌ edit waiting";
const DELETION: &str = "◌ deletion waiting";
const REACTION: &str = "◌ reaction waiting";

/// Which changes of ours to a message wait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ChangesWaiting {
    pub edit: bool,
    pub deletion: bool,
    pub reaction: bool,
}

impl ChangesWaiting {
    /// What is said of them, each by itself.
    pub fn labels(self) -> impl Iterator<Item = &'static str> {
        let all = [
            (self.edit, EDIT),
            (self.deletion, DELETION),
            (self.reaction, REACTION),
        ];
        let waiting = all.into_iter().filter(|(waits, _)| *waits);
        waiting.map(|(_, label)| label)
    }

    /// Whether `words` are one of these labels.
    pub fn is_label(words: &str) -> bool {
        [EDIT, DELETION, REACTION].contains(&words)
    }
}
