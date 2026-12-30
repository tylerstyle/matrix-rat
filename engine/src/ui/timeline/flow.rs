//! What a message takes from those before it: whether a new day begins, whether its sender is named
//! again, and whether it is a further message of a run.

use crate::model::{Message, MsgKind, Shield};

/// What the rows of a message take from the messages before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) struct Before {
    /// A day divider goes first: the message before was on another day.
    pub(super) day: bool,
    /// The sender's name and the time go first.
    pub(super) header: bool,
    /// An empty row goes first.
    pub(super) gap: bool,
    /// A further message of a run of one sender's messages, under the header of the
    /// first: its first line starts with a dot ([`DOT`](super::row::DOT)) to tell it from the one before.
    pub(super) further: bool,
    /// The message before it, from the same sender, carries the same shield.
    pub(super) repeated_shield: bool,
}

/// What tells the day of a message from another's: its date; for one without (the
/// demo's) its day in words. Not the worker's words for a message that has a date:
/// made on the worker's day, they stay as they were after midnight until the room
/// changes again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Day<'a> {
    Date(jiff::civil::Date),
    Words(&'a str),
}

impl<'a> Day<'a> {
    fn of(message: &'a Message) -> Self {
        message.date.map_or(Self::Words(&message.day), Self::Date)
    }
}

/// What the rows so far showed, to decide on day dividers, sender headers and the dots
/// of further messages of a run.
#[derive(Default)]
pub(super) struct Flow<'a> {
    last_day: Option<Day<'a>>,
    /// The last message of the sender whose header is the last one, while what follows
    /// is theirs. Senders are told apart by their user IDs: two people may go by the
    /// same name (see `Message::same_sender`).
    last_sender: Option<&'a Message>,
}

impl<'a> Flow<'a> {
    /// What the message at `i` takes from the messages before it; the flow moves past it.
    pub(super) fn next(&mut self, messages: &'a [Message], i: usize) -> Before {
        let message = &messages[i];
        match message.kind {
            // A line of its own: whoever speaks next gets a header again.
            MsgKind::ReadMarker | MsgKind::System => {
                self.last_sender = None;
                return Before::default();
            }
            MsgKind::Text
            | MsgKind::Emote
            | MsgKind::Notice
            | MsgKind::Redacted
            | MsgKind::Undecryptable => {}
        }
        let repeated_shield = i > 0 && message.shield.is_some() && {
            let before = &messages[i - 1];
            before.shield == message.shield
                && before.same_sender(message)
                && Day::of(before) == Day::of(message)
        };
        let day = self.last_day != Some(Day::of(message));
        let is_emote = message.kind == MsgKind::Emote;
        let same = self.last_sender.is_some_and(|last| {
            last.same_sender(message)
                && (last.kind == MsgKind::Notice) == (message.kind == MsgKind::Notice)
                && (last.shield == Some(Shield::SenderMismatch))
                    == (message.shield == Some(Shield::SenderMismatch))
        });
        let header = !is_emote && (day || !same);
        let gap = !day && (header || (is_emote && self.last_sender.is_some()));
        // An action line names its sender itself, and never goes on a run: no dot.
        let further = !is_emote && !header;
        self.last_day = Some(Day::of(message));
        // An action line stands alone: whoever speaks next gets a header again.
        self.last_sender = (!is_emote).then_some(message);
        Before {
            day,
            header,
            gap,
            further,
            repeated_shield,
        }
    }
}

#[cfg(test)]
mod tests;
