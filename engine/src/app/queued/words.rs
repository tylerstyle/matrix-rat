//! What is not sent yet in words, for the questions before a logout and before a room is left:
//! messages, voice messages, files and drafts, with their number where the app knows it.

use super::{App, Rooms};
use crate::matrix::Queued;
use crate::text::join_and;

/// What is not sent of the rooms that a question is about.
pub(super) struct Waits {
    /// In the send queue, files among them, or a text or a change that is on its way there.
    pub(super) messages: Queued,
    /// Voice messages recorded here that wait in the message box or are on their way from there to
    /// the send queue, and one being recorded.
    pub(super) voice: usize,
    /// Other files there or on their way, and those being read for the message box.
    pub(super) files: usize,
    pub(super) drafts: usize,
}

impl Waits {
    /// Whether only drafts wait, of which everybody knows that they are not sent.
    pub(super) fn are_drafts(&self) -> bool {
        self.messages == Queued::Nothing && self.voice + self.files == 0
    }

    /// Whether nothing is known to wait, and nobody knows whether something does.
    pub(super) fn is_only_a_maybe(&self) -> bool {
        self.messages == Queued::Unknown && self.voice + self.files + self.drafts == 0
    }

    /// All of it, one after the other, and whether that is a single thing. None where nothing is
    /// known to wait (which says nothing if nobody knows about the messages).
    pub(super) fn listed(&self) -> Option<(String, bool)> {
        // ("Some messages" are not a single thing, whatever their number is.)
        let (messages, number) = match self.messages {
            Queued::Something(0) => (Some("some messages".to_owned()), 2),
            Queued::Something(n) => (so_many(n, "message"), n),
            Queued::Unknown => (None, 2),
            Queued::Nothing => (None, 0),
        };
        let mut all: Vec<String> = [
            messages,
            so_many(self.voice, "voice message"),
            so_many(self.files, "file"),
            so_many(self.drafts, "draft"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if all.is_empty() {
            return None;
        }
        if self.messages == Queued::Unknown {
            all.push("maybe some messages".to_owned());
        }
        let is_one = number + self.voice + self.files + self.drafts == 1;
        Some((join_and(&all), is_one))
    }

    /// All of it in few words, for where there is room for two or three lines, on a phone with its
    /// keyboard open. So all but the drafts is one number: of messages, if it is not only files or
    /// only voice messages, and without that word beside drafts. None where nothing waits.
    pub(super) fn in_short(&self) -> Option<String> {
        let drafts = so_many(self.drafts, "draft");
        let number = match (self.messages, self.voice + self.files) {
            (Queued::Something(0), _) => "some".to_owned(),
            (Queued::Something(n), boxed) => (n + boxed).to_string(),
            (Queued::Nothing, 0) => return drafts,
            (Queued::Nothing, boxed) => boxed.to_string(),
            // Nobody knows whether there are more.
            (Queued::Unknown, 0) => {
                return Some(match drafts {
                    Some(drafts) => format!("{drafts}, maybe more"),
                    None => "maybe unsent messages".to_owned(),
                });
            }
            (Queued::Unknown, boxed) => format!("{boxed}+"),
        };
        let what = match (self.messages, self.voice, self.files) {
            (Queued::Nothing, 0, _) => "file",
            (Queued::Nothing, _, 0) => "voice message",
            _ => "message",
        };
        Some(match (drafts, number.as_str()) {
            (Some(drafts), _) => format!("{number} unsent, {drafts}"),
            (None, "some") => "unsent messages".to_owned(),
            (None, "1") => format!("1 unsent {what}"),
            (None, _) => format!("{number} unsent {what}s"),
        })
    }
}

/// `1 file`, `2 files`; nothing for none.
pub(in crate::app) fn so_many(n: usize, what: &str) -> Option<String> {
    match n {
        0 => None,
        1 => Some(format!("1 {what}")),
        n => Some(format!("{n} {what}s")),
    }
}

impl App {
    /// What a logout finds not sent, for the beginning of a sentence, and how the sentence goes on
    /// about it. (Where nobody knows, it does not say that nothing waits.)
    pub(in crate::app) fn unsent_words(&self) -> Option<(String, &'static str)> {
        let waits = self.not_sent_in(&Rooms::All);
        let Some((mut all, is_one)) = waits.listed() else {
            let maybe = waits.messages == Queued::Unknown;
            return maybe.then(|| ("Some messages may not be sent yet".to_owned(), "them"));
        };
        if let Some(first) = all.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let (is, it) = match is_one {
            true => ("is", "it"),
            false => ("are", "them"),
        };
        Some((format!("{all} {is} not sent yet"), it))
    }

    /// The same, in few words ([`Waits::in_short`]), or in fewer where it is not `alone`.
    pub(in crate::app) fn unsent_in_short(&self, alone: bool) -> Option<String> {
        let waits = self.not_sent_in(&Rooms::All);
        match waits.is_only_a_maybe() && !alone {
            true => Some("maybe some unsent".to_owned()),
            false => waits.in_short(),
        }
    }
}

#[cfg(test)]
mod tests;
