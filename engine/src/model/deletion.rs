//! Who deleted a message and why, and the line that says so in its place.

use std::fmt;

/// Who deleted a message, and why.
#[derive(Clone, PartialEq, Eq)]
pub struct Deletion {
    /// Made safe for one line and at most [`Deletion::REASON_MAX`] columns; `None`
    /// where none was given. Someone else's text: never logged, never handed to agents.
    pub reason: Option<String>,
    pub by: DeletedBy,
}

/// Who deleted a message.
#[derive(Clone, PartialEq, Eq)]
pub enum DeletedBy {
    /// Its sender, or someone not known: the server did not say.
    Sender,
    /// We did, someone else's message.
    Us,
    /// Someone else did: a moderator. `name` as the timeline shows names (with the
    /// user ID where someone else goes by it too, see [`super::mark_namesakes`]); the user ID
    /// until the name is known.
    Other { user_id: String, name: String },
}

impl Deletion {
    /// The longest reason kept, in columns.
    pub const REASON_MAX: usize = 500;

    /// The line a deleted message shows: "Message deleted: why", "Deleted by carol:
    /// why", "Deleted by you".
    pub fn line(&self) -> String {
        let who = match &self.by {
            DeletedBy::Sender => "Message deleted",
            DeletedBy::Us => "Deleted by you",
            DeletedBy::Other { name, .. } => &format!("Deleted by {name}"),
        };
        match &self.reason {
            Some(reason) => format!("{who}: {reason}"),
            None => who.to_owned(),
        }
    }
}

/// Hand-written: the reason and who deleted it stay out of logs.
impl fmt::Debug for Deletion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Deletion")
            .field("reason", &self.reason.is_some())
            .field("by", &self.by)
            .finish()
    }
}

/// Hand-written: who it was stays out of logs.
impl fmt::Debug for DeletedBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sender => "Sender",
            Self::Us => "Us",
            Self::Other { .. } => "Other",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Message, MsgKind};

    /// What a deleted message shows, and that its Debug says nothing of who or why.
    #[test]
    fn a_deleted_line_names_who_and_why_and_debug_neither() {
        let line = |reason: Option<&str>, by: DeletedBy| {
            Deletion {
                reason: reason.map(str::to_owned),
                by,
            }
            .line()
        };
        assert_eq!(
            line(Some("sent to the wrong room"), DeletedBy::Sender),
            "Message deleted: sent to the wrong room"
        );
        assert_eq!(line(None, DeletedBy::Sender), "Message deleted");
        assert_eq!(line(Some("oops"), DeletedBy::Us), "Deleted by you: oops");
        let carol = || DeletedBy::Other {
            user_id: "@carol:example.org".into(),
            name: "carol".into(),
        };
        assert_eq!(
            line(Some("spam link"), carol()),
            "Deleted by carol: spam link"
        );
        assert_eq!(line(None, carol()), "Deleted by carol");
        // Demo data without a deletion shows its body.
        let demo = Message {
            kind: MsgKind::Redacted,
            body: "Message deleted".into(),
            ..Message::default()
        };
        assert_eq!(demo.deleted_line(), "Message deleted");

        let message = Message {
            kind: MsgKind::Redacted,
            deleted: Some(Deletion {
                reason: Some("secret reason".into()),
                by: carol(),
            }),
            ..Message::default()
        };
        let debug = format!("{message:?}");
        for secret in ["secret", "carol", "example.org"] {
            assert!(!debug.contains(secret), "{secret} in {debug}");
        }
        assert!(
            debug.contains("Deletion { reason: true, by: Other }"),
            "{debug}"
        );
    }
}
