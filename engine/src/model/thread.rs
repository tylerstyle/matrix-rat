//! A thread in two places: the line under the message that began it ([`ThreadSummary`]), and its
//! row in the list of a room's threads ([`ThreadInfo`]). The thread itself, when it is open, is in
//! `crate::app`.

use std::fmt;

use super::Message;

/// One line under a message that started a thread.
#[derive(Clone, Default)]
pub struct ThreadSummary {
    pub replies: u32,
    /// Sender and start of the newest reply, when known.
    pub latest: Option<(String, String)>,
    /// The user ID of the newest reply's sender, when known (see [`super::mark_namesakes`]).
    pub latest_sender: Option<String>,
    /// There are replies the user has not read.
    pub unread: bool,
    /// The replies themselves, for the demo only; with an account they are loaded
    /// when the thread is opened.
    pub demo_replies: Vec<Message>,
}

/// Hand-written: the newest reply's sender and text stay out of logs.
impl fmt::Debug for ThreadSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadSummary")
            .field("replies", &self.replies)
            .field("latest", &self.latest.is_some())
            .field("unread", &self.unread)
            .field("demo_replies", &self.demo_replies.len())
            .finish()
    }
}

impl ThreadSummary {
    /// The summary of a thread whose replies are all at hand (the demo).
    pub fn of(replies: Vec<Message>) -> Option<Self> {
        let latest = replies.last()?;
        Some(Self {
            replies: replies.len() as u32,
            latest: Some((latest.sender_name().into_owned(), latest.body.clone())),
            latest_sender: latest.sender_id.clone(),
            unread: false,
            demo_replies: replies,
        })
    }
}

/// One thread of a room, as the threads popup lists it. All text is made safe for the
/// terminal before it gets here.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ThreadInfo {
    /// Event id of the message the thread starts at; in the demo `demo:` and its
    /// position in the room.
    pub root: String,
    /// Who started the thread, and the first line of what they wrote.
    pub sender: String,
    pub text: String,
    pub replies: u32,
    /// Who wrote the newest reply, and when, as far as known.
    pub latest_sender: Option<String>,
    pub latest_when: Option<String>,
    /// There are replies the user has not read.
    pub unread: bool,
    /// The user started the thread or answered in it, as far as known.
    pub mine: bool,
}

/// Counts and flags only: names, text and ids stay out of logs.
impl fmt::Debug for ThreadInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ThreadInfo({} replies, unread: {}, mine: {})",
            self.replies, self.unread, self.mine
        )
    }
}
