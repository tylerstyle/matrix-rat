//! Files that are with the worker but not in the conversation yet: when they get a stand-in there, when
//! the message itself takes its place, and which of them the user wants back.

use std::time::Duration;

use super::BigUploads;
use super::behind::DeferredSend;
use crate::app::App;
use crate::app::attach::Scope;
use crate::model::{ItemRef, Message};
use crate::time::Instant;

/// The files of a send have stand-ins once it is with the worker for this long.
const SHOWN_AFTER: Duration = Duration::from_secs(1);

/// The stand-in of a file in the send queue waits no longer than this for the message, which is
/// there after a few milliseconds. It may have come and gone while the app was stopped.
const MESSAGE_WITHIN: Duration = Duration::from_secs(2);

/// A send that is with the worker: the stand-ins of its files that are not in the conversation
/// yet.
pub(super) struct ReadNow {
    pub(super) send_id: u64,
    pub(super) scope: Scope,
    /// When the worker got it.
    pub(super) since: Instant,
    /// They are on the screen where the conversation is open: since it took too long
    /// ([`SHOWN_AFTER`]), or since it waited for a big upload. That stays so.
    pub(super) shown: bool,
    pub(super) files: Vec<FileOut>,
}

/// One file of a [`ReadNow`].
pub(super) struct FileOut {
    /// Its place in the send, and in the order of all.
    pub(super) at: usize,
    pub(super) order: u64,
    /// Its stand-in. In the send queue it has the message's own number (`Message::item`).
    pub(super) message: Message,
    /// Since when it is in the send queue. The message itself takes the stand-in's place.
    pub(super) queued: Option<Instant>,
    /// What the server calls its message, if that is known already.
    pub(super) went: Option<ItemRef>,
}

/// The user has asked the worker to take out a file (Del), and has heard nothing of the file since.
pub(super) struct Asked {
    pub(super) send: u64,
    pub(super) at: usize,
    pub(super) room_id: String,
}

impl BigUploads {
    /// `send` goes to the worker. Its files are shown as on their way once that has taken a
    /// second ([`Self::beat`]); those that were shown as waiting stay.
    pub(in crate::app) fn show_as_read(&mut self, send: &DeferredSend) {
        let messages = send.messages(true).enumerate();
        self.read_now.push(ReadNow {
            send_id: send.send_id,
            scope: send.scope.clone(),
            since: Instant::now(),
            shown: send.waits_for.is_some(),
            files: messages
                .map(|(at, (order, message))| FileOut {
                    at,
                    order,
                    message,
                    queued: None,
                    went: None,
                })
                .collect(),
        });
    }

    /// The worker told of the file at `at` of `send`. In the send queue it is the message
    /// `queued`, and its stand-in stays until the conversation shows that. A refused one is shown
    /// no more. False if nothing of it was on the screen.
    pub(in crate::app) fn read_file_of(
        &mut self,
        send: u64,
        at: usize,
        queued: Option<&ItemRef>,
    ) -> bool {
        let Some(read) = self.read_now.iter_mut().find(|read| read.send_id == send) else {
            return false;
        };
        let Some(place) = read.files.iter().position(|file| file.at == at) else {
            return false;
        };
        match queued.filter(|_| read.shown) {
            Some(queued) => {
                let file = &mut read.files[place];
                file.message.item = Some(queued.clone());
                file.queued = Some(Instant::now());
            }
            None => {
                read.files.remove(place);
            }
        }
        read.shown
    }

    /// `send` is answered: none of its files is on its way to the send queue any more. False if
    /// nothing of it was on the screen.
    pub(super) fn settled(&mut self, send: u64) -> bool {
        let Some(at) = self.read_now.iter().position(|read| read.send_id == send) else {
            return false;
        };
        let read = &mut self.read_now[at];
        let shown = read.shown;
        read.files.retain(|file| file.queued.is_some());
        if read.files.is_empty() {
            self.read_now.remove(at);
        }
        shown
    }

    /// The conversation `scope` is to show `messages`: the files among them need no stand-in. With
    /// a quick server one may be sent before the first list that has it is made, and stands there
    /// by what the server calls it.
    pub(super) fn are_there(&mut self, scope: &Scope, messages: &[Message]) {
        let is_there = |item: &ItemRef| messages.iter().any(|it| it.item.as_ref() == Some(item));
        for read in self.read_now.iter_mut().filter(|read| read.scope == *scope) {
            read.files.retain(|file| {
                let mut called = file.message.item.iter().chain(&file.went);
                !called.any(is_there)
            });
        }
        self.read_now.retain(|read| !read.files.is_empty());
    }

    /// The message that is `number` in the send queue is called `event_id` by the server. False if
    /// it is none of these files.
    pub(in crate::app) fn went(&mut self, number: &str, event_id: &str) -> bool {
        let is_it = |item: &ItemRef| matches!(item, ItemRef::Transaction(its) if its == number);
        let mut files = self.read_now.iter_mut().flat_map(|read| &mut read.files);
        let Some(file) = files.find(|file| file.message.item.as_ref().is_some_and(is_it)) else {
            return false;
        };
        file.went = Some(ItemRef::Event(event_id.to_owned()));
        true
    }

    /// The time goes on: stand-ins come and go by themselves. True if some did.
    pub(super) fn beat(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for read in &mut self.read_now {
            if !read.shown && now.saturating_duration_since(read.since) >= SHOWN_AFTER {
                read.shown = true;
                changed = true;
            }
            let before = read.files.len();
            read.files.retain(|file| {
                let waits = |since| now.saturating_duration_since(since) < MESSAGE_WITHIN;
                file.queued.is_none_or(waits)
            });
            changed |= read.files.len() < before;
        }
        self.read_now.retain(|read| !read.files.is_empty());
        changed
    }

    /// The file with the worker that has the stand-in `id`, and its send.
    pub(super) fn with_the_worker(&self, id: u64) -> Option<(&ReadNow, &FileOut)> {
        let is_it = |shown: &Message| shown.local.is_some_and(|local| local.id == id);
        self.read_now.iter().find_map(|read| {
            let file = read.files.iter().find(|file| is_it(&file.message))?;
            Some((read, file))
        })
    }

    /// The worker says what becomes of the file at `at` of `send`: the room of that, if the user has
    /// pressed Del on it and has heard nothing of it since.
    pub(in crate::app) fn answered(&mut self, send: u64, at: usize) -> Option<String> {
        let mut asked = self.asked.iter();
        let place = asked.position(|asked| (asked.send, asked.at) == (send, at))?;
        Some(self.asked.remove(place).room_id)
    }

    /// The user is told of the files of `send` that were not sent: of all if there is no `at`.
    /// What the worker says of Del on them is no news then.
    pub(in crate::app) fn told_of(&mut self, send: u64, at: Option<usize>) {
        let is_told = |asked: &Asked| asked.send == send && at.is_none_or(|at| asked.at == at);
        self.asked.retain(|asked| !is_told(asked));
    }

    /// The user took out the file at `at` of `send`. The caption, if it was shown with that, goes
    /// with the next.
    pub(in crate::app) fn take_out(&mut self, send: u64, at: usize) {
        let Some(read) = self.read_now.iter_mut().find(|read| read.send_id == send) else {
            return;
        };
        if let Some(place) = read.files.iter().position(|file| file.at == at) {
            let gone = read.files.remove(place).message;
            if let Some((_, caption)) = gone.body.split_once('\n')
                && let Some(next) = read.files.get_mut(place)
            {
                next.message.body.push('\n');
                next.message.body.push_str(caption);
            }
        }
    }
}

impl App {
    /// Messages of ours are with the server: the number that each had in the send queue, and what
    /// the server calls it. The conversation may show one already whose stand-in is still there.
    pub(in crate::app) fn files_went(&mut self, went: &[(String, String)]) {
        let mut any = false;
        for (number, event_id) in went {
            any |= self.big_uploads.went(number, event_id);
        }
        if any {
            self.show_big_uploads();
        }
    }

    /// For the tests: every send that is with the worker has been there for a second.
    #[cfg(test)]
    pub(crate) fn a_second_passes(&mut self) {
        for read in &mut self.big_uploads.read_now {
            read.since -= SHOWN_AFTER;
        }
        self.files_out_tick();
    }

    /// The time goes on: a file that is on its way for long is shown.
    pub(in crate::app) fn files_out_tick(&mut self) {
        if self.big_uploads.beat() {
            self.show_big_uploads();
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests;
