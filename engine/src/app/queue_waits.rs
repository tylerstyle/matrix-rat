//! What waits in the send queue of the open room, and for what, in the words of the message box
//! ([`HeldUp`]). Each such message is marked in the chat as well. But what holds it up may stand far up,
//! or in another conversation of the room. So the box says where, and a click or a key leads there.
//!
//! What was not sent and is among the loaded messages of the open conversation counts as shown
//! ([`Place::Shown`]), also if the user has scrolled away from it: it is marked there, and as nothing
//! waits for it yet, the box is silent. Once something does, the box says so and leads there.
//!
//! What failed and is tried again by itself waits like the rest, and is counted with it.

use super::App;
use super::sends_wait::Said;
use crate::action::{Action, Pane};
use crate::matrix::{HeldUp, NotSent};
use crate::model::{ItemRef, Message};

/// Where something was not sent, seen from the conversation that is open.
enum Place {
    /// It is among the messages that are loaded, and marked there. (It need not be on the screen.)
    Shown,
    /// In the open conversation, and not loaded.
    Here,
    Room,
    Thread,
    OtherThread,
}

impl Place {
    /// After "2 messages wait: ", and after "2 wait: " where that has no room: 16 columns at most, as in
    /// [`super::sends_wait`].
    fn behind(&self) -> (&'static str, &'static str) {
        match self {
            Self::Shown | Self::Here => ("for one not sent", "for one not sent"),
            Self::Room => ("for one not sent in the room", "✕ in the room"),
            Self::Thread => ("for one not sent in a thread", "✕ in a thread"),
            Self::OtherThread => ("for one not sent in another thread", "✕ other thread"),
        }
    }

    /// While nothing waits here yet. What is shown says it itself.
    fn alone(&self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Shown => return None,
            Self::Here => (
                "✕ one was not sent, and what you write waits for it",
                "✕ one was not sent",
            ),
            Self::Room => (
                "✕ not sent in the room, and what you write waits for it",
                "✕ not sent in the room",
            ),
            Self::Thread => (
                "✕ not sent in a thread, and what you write waits for it",
                "✕ not sent in a thread",
            ),
            Self::OtherThread => (
                "✕ not sent in another thread, and what you write waits for it",
                "✕ in another thread",
            ),
        })
    }
}

/// "2 messages wait" and "2 wait", for these messages, and changes of messages, that wait.
fn how_much(messages: usize, changes: usize) -> (String, String) {
    let wide = match (messages, changes) {
        (1, 0) => "1 message waits".to_owned(),
        (n, 0) => format!("{n} messages wait"),
        (0, 1) => "1 change waits".to_owned(),
        (0, n) => format!("{n} changes wait"),
        (messages, changes) => format!("{} wait", messages + changes),
    };
    let narrow = match messages + changes {
        1 => "1 waits".to_owned(),
        n => format!("{n} wait"),
    };
    (wide, narrow)
}

impl App {
    pub(super) fn on_queue_waits(&mut self, room_id: String, held_up: Option<HeldUp>) {
        let is_open = self.open_room_id() == Some(room_id.as_str());
        match held_up {
            // As for what waits before it gets into the queue.
            Some(_) if self.worker_crashing => {}
            Some(held_up) => {
                self.sends_wait.queues.insert(room_id, held_up);
            }
            None => {
                self.sends_wait.queues.remove(&room_id);
            }
        }
        if is_open && !self.leads_somewhere() {
            self.sends_wait.leads_to = None;
        }
    }

    /// False once the message that the user is on the way to went after all, or was thrown away.
    fn leads_somewhere(&self) -> bool {
        match self.held_up_here() {
            None => false,
            Some(HeldUp::NotSent(Some(it))) => Some(&it.item) == self.sends_wait.leads_to.as_ref(),
            // It may be there still: only the first reason is told, and what was refused is not always
            // found at once.
            Some(
                HeldUp::NoConnection
                | HeldUp::TriesAgain
                | HeldUp::Checking
                | HeldUp::NotSent(None),
            ) => true,
        }
    }

    fn held_up_here(&self) -> Option<&HeldUp> {
        self.sends_wait.queues.get(self.open_room_id()?)
    }

    fn not_sent_here(&self) -> Option<&NotSent> {
        match self.held_up_here()? {
            HeldUp::NotSent(not_sent) => not_sent.as_ref(),
            HeldUp::NoConnection | HeldUp::TriesAgain | HeldUp::Checking => None,
        }
    }

    /// Whether something in the open room was not sent and can be gone to.
    pub(super) fn has_not_sent(&self) -> bool {
        self.not_sent_here().is_some()
    }

    fn place_of(&self, not_sent: &NotSent) -> Place {
        if self.position_of(&not_sent.item).is_some() {
            return Place::Shown;
        }
        match (not_sent.thread.as_deref(), self.threads.open_root()) {
            (there, here) if there == here => Place::Here,
            (None, _) => Place::Room,
            (Some(_), None) => Place::Thread,
            (Some(_), Some(_)) => Place::OtherThread,
        }
    }

    /// Where the open conversation has this message.
    pub(super) fn position_of(&self, item: &ItemRef) -> Option<usize> {
        let is_it = |message: &Message| message.item.as_ref() == Some(item);
        self.messages().iter().position(is_it)
    }

    /// Why nothing goes out of the send queue of the open room, if something waits in it here, or would.
    pub(super) fn queue_waits_here(&self) -> Option<Said> {
        let held_up = self.held_up_here()?;
        let (mut messages, mut changes) = (0, 0);
        for message in self.messages() {
            messages += usize::from(message.is_waiting());
            changes += message.changes_waiting();
        }
        let place = self.not_sent_here().map(|not_sent| self.place_of(not_sent));
        let leads_to = place.is_some().then_some(Action::GoToNotSent);
        if messages + changes == 0 {
            let (wide, narrow) = place?.alone()?;
            return Some(Said {
                wide: wide.to_owned(),
                narrow: narrow.to_owned(),
                leads_to,
            });
        }
        let (wide_step, narrow_step) = match (held_up, place) {
            (HeldUp::NoConnection, _) => ("no connection", "no connection"),
            (HeldUp::TriesAgain, _) => ("trying again soon", "retrying soon"),
            (HeldUp::Checking, _) => ("looking who is in the room", "checking members"),
            (HeldUp::NotSent(_), place) => place.unwrap_or(Place::Here).behind(),
        };
        let (wide, narrow) = how_much(messages, changes);
        Some(Said {
            wide: format!("{wide}: {wide_step}"),
            narrow: format!("{narrow}: {narrow_step}"),
            leads_to,
        })
    }

    /// Goes to what was not sent in the open room and holds up what was written after it.
    pub(super) fn go_to_not_sent(&mut self) {
        let (Some(not_sent), Some(room_id)) = (self.not_sent_here().cloned(), self.room_id())
        else {
            self.show_toast("Nothing is held up here by something that was not sent");
            return;
        };
        if self.goes_to_item(&not_sent.item) {
            return;
        }
        let NotSent { thread, item } = not_sent;
        if let ItemRef::Event(event_id) = item {
            return self.jump_to_event(room_id, event_id, thread);
        }
        // It is the newest there, or stands among the newest. No jump leads to it, as the server does not
        // know it.
        if self.threads.open_root() != thread.as_deref() {
            self.leave_thread();
            if let Some(root) = thread {
                self.enter_thread_from_jump(root);
            }
        }
        self.return_to_live();
        self.sends_wait.leads_to = Some(item);
    }

    /// The open conversation has got its messages. If the user is on the way to one of them, it is
    /// selected.
    pub(super) fn follow_lead(&mut self) {
        if let Some(item) = self.sends_wait.leads_to.clone() {
            self.goes_to_item(&item);
        }
    }

    /// Selects the message, if it is loaded.
    fn goes_to_item(&mut self, item: &ItemRef) -> bool {
        let Some(at) = self.position_of(item) else {
            return false;
        };
        self.cancel_pending_jump();
        self.set_focus(Pane::Timeline);
        self.timeline.selected = Some(at);
        self.timeline.reveal_selected = true;
        true
    }
}

#[cfg(test)]
mod tests;
