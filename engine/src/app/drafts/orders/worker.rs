//! The worker, as far as drafts go: it does what the app told it, late or never, and the app hears of
//! that in its own time.

use std::collections::HashSet;

use super::{Fate, World, saved, words_of};
use crate::app::drafts::{App, Scope};
use crate::format::Outgoing;
use crate::matrix::{MatrixCmd, MatrixEvent, below_stored, without_written};

/// What the worker knows of the stored draft of a conversation (`matrix::drafts::First`).
#[derive(Default)]
pub(super) struct First {
    pub(super) text: Option<String>,
    /// All that was there as the session read it first, whosever it is.
    pub(super) read: String,
    told: bool,
    asked: bool,
    /// The app has written something below it.
    below: bool,
}

impl First {
    fn reads(&mut self, held: String) {
        if self.text.is_none() {
            self.read.clone_from(&held);
            self.text = Some(held);
        }
    }
}

/// The conversation whose draft `command` has the worker store.
fn place(command: &MatrixCmd) -> Option<Scope> {
    match command {
        MatrixCmd::InThread { root, command } => Some((place(command)?.0, Some(root.clone()))),
        MatrixCmd::SaveDraft { room_id, .. } => Some((room_id.clone(), None)),
        _ => None,
    }
}

impl World {
    /// Takes what the app told the worker. What is sent has been in view.
    pub(super) fn drain(&mut self) {
        let mut commands: Vec<MatrixCmd> =
            std::iter::from_fn(|| self.commands.try_recv().ok()).collect();
        // (The drafts that go to the store at one time come in the order of a map, another one at
        // each run.)
        let both_save =
            |one: &MatrixCmd, other: &MatrixCmd| saved(one).is_some() && saved(other).is_some();
        for drafts in commands.chunk_by_mut(both_save) {
            drafts.sort_by_cached_key(place);
        }
        for command in commands {
            let (thread, inner) = match &command {
                MatrixCmd::InThread { root, command } => (Some(root), &**command),
                command => (None, command),
            };
            if let MatrixCmd::Send {
                message,
                send,
                room_id,
                ..
            } = inner
            {
                self.changed
                    .insert((room_id.clone(), thread.cloned()), None);
                let (Outgoing::Text { plain, .. }
                | Outgoing::Emote { plain, .. }
                | Outgoing::Notice { plain, .. }) = message
                else {
                    panic!("a text was sent");
                };
                let words: Vec<String> = words_of(plain).map(str::to_owned).collect();
                if let Some(word) = words.iter().find(|word| !self.in_view.contains(*word)) {
                    self.fail(&format!("{word} was sent and never in view"));
                }
                self.out.insert(*send, words);
            }
            self.queue.push_back(command);
        }
    }

    /// The worker does what it was told first (`matrix::rooms`, `matrix::drafts`).
    pub(super) fn work(&mut self) -> bool {
        if !self.up {
            return false;
        }
        let Some(command) = self.queue.pop_front() else {
            return false;
        };
        let (thread, command) = match command {
            MatrixCmd::InThread { root, command } => (Some(root), *command),
            command => (None, command),
        };
        match command {
            MatrixCmd::OpenRoom { room_id, .. } => self.tell_draft((room_id, None)),
            MatrixCmd::OpenThread { room_id, root, .. } => self.tell_draft((room_id, Some(root))),
            MatrixCmd::SaveDraft {
                room_id,
                text,
                below_stored,
                save,
            } => self.save((room_id, thread), text, below_stored, save),
            MatrixCmd::Send { send, .. } => {
                if self.dice.one_in(4) {
                    self.events.push_back(MatrixEvent::TextNotSent {
                        send,
                        reason: "no".to_owned(),
                    });
                } else {
                    for word in self.out.get(&send).into_iter().flatten() {
                        self.words.get_mut(word).expect("a word").1 = Fate::Open;
                    }
                    self.events.push_back(MatrixEvent::TextQueued(send));
                }
            }
            _ => {}
        }
        true
    }

    fn tell_draft(&mut self, scope: Scope) {
        let held = self.store.get(&scope).cloned().unwrap_or_default();
        if !held.trim().is_empty() {
            self.list.insert(scope.clone());
        }
        let first = self.firsts.entry(scope.clone()).or_default();
        first.asked = true;
        if !std::mem::replace(&mut first.told, true) {
            first.reads(held);
            let text = first.text.clone().unwrap_or_default();
            let (room_id, thread) = scope;
            self.on_the_way.push(MatrixEvent::Draft {
                room_id,
                thread,
                text,
            });
        }
    }

    fn save(&mut self, scope: Scope, text: String, below: bool, save: u64) {
        let (room_id, thread) = scope.clone();
        // (Where the file has none of it the answer is heard at once: each number is the order it
        // was.)
        let waits = self.app.offline_drafts.file_waits.contains_key(&scope);
        let known = self.known.contains(&room_id.as_str());
        if known {
            let held = self.store.get(&scope).cloned().unwrap_or_default();
            let first = self.firsts.entry(scope.clone()).or_default();
            let text = if below {
                first.reads(held);
                let mut before = first.text.take().unwrap_or_default();
                if !std::mem::replace(&mut first.below, true) {
                    before.truncate(without_written(&before, &text).len());
                }
                let joined = below_stored(&before, &text);
                first.text = Some(before.clone());
                self.goes_on_below(&before, &text);
                joined
            } else {
                *first = First {
                    told: true,
                    asked: first.asked,
                    ..First::default()
                };
                text
            };
            let first = self.firsts.entry(scope.clone()).or_default();
            if first.asked
                && !first.told
                && let Some(text) = &first.text
            {
                first.told = true;
                self.events.push_back(MatrixEvent::Draft {
                    room_id: room_id.clone(),
                    thread: thread.clone(),
                    text: text.clone(),
                });
            }
            if !self.full {
                if !text.trim().is_empty() {
                    self.list.insert(scope.clone());
                }
                self.store.insert(scope, text);
            }
        }
        if !known || self.full {
            self.events.push_back(MatrixEvent::DraftNotSaved {
                room_id,
                thread,
                save,
            });
        } else {
            let saved = MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            };
            match waits {
                true => self.events.push_back(saved),
                false => self.app.on_matrix(saved),
            }
        }
    }

    /// `written` goes below `stored`, which nobody has told the app, or not since something came back
    /// there. If it goes on from a draft that the user had seen before, and the store still ends with
    /// that, the draft is there twice: the same words may have been written twice, so nobody takes
    /// one of the two out.
    pub(super) fn goes_on_below(&mut self, stored: &str, written: &str) {
        let stored: Vec<&str> = stored.split("\n\n").collect();
        let written: Vec<&str> = written.split("\n\n").collect();
        // (All of it is what `below_stored` sees.)
        let common = (1..written.len()).rev();
        let mut common = common.filter(|n| stored.ends_with(&written[..*n]));
        let Some(twice) = common.next() else {
            return;
        };
        let twice = written[..twice].iter().flat_map(|text| words_of(text));
        let twice: Vec<String> = twice.map(str::to_owned).collect();
        self.may_return.extend(twice.iter().cloned());
        self.may_double.extend(twice);
    }

    /// The app hears `event`.
    fn hear(&mut self, event: MatrixEvent) {
        let mut sent = Vec::new();
        match &event {
            // (From here on the store is not the only one that has it.)
            MatrixEvent::Draft {
                room_id,
                thread,
                text,
            } => {
                let scope = (room_id.clone(), thread.clone());
                self.confirmed.remove(&scope);
                if !self.app.drafts.told.contains(&scope) {
                    for own in self.texts_of(&scope) {
                        self.goes_on_below(text, &own);
                    }
                    // What is above the words that the user has written again may be a command by
                    // itself, and no draft any more.
                    let written = self.app.drafts.stored.get(&scope);
                    let unseen = without_written(text, written.map_or("", String::as_str));
                    if crate::upload::command_argument(unseen).is_some() {
                        let words: HashSet<&str> = words_of(unseen).collect();
                        self.only_open(|word| words.contains(word));
                    }
                }
            }
            MatrixEvent::LoggedIn { .. } => return self.logs_in(event),
            MatrixEvent::TextQueued(send) => {
                sent = self.out.remove(send).unwrap_or_default();
                for word in &sent {
                    self.words.get_mut(word).expect("a word").1 = Fate::Sent;
                }
                if self.waiting.is_some()
                    && let Some(word) = sent.first()
                {
                    let scope = self.words[word].0.clone();
                    self.sent.push((scope, sent.clone()));
                }
            }
            _ => {}
        }
        self.told(event);
        self.one_of_two(&sent);
        self.drain();
    }

    pub(super) fn told(&mut self, event: MatrixEvent) {
        self.may_give_back(|app| app.on_matrix(event));
    }

    /// `what` may give messages back that nobody has confirmed. If the user's own is all there
    /// is of a text that was there twice, it is one they have seen.
    pub(super) fn may_give_back(&mut self, what: impl FnOnce(&mut App)) {
        let there = |world: &Self, word: &String| {
            let texts = world.kept_of(&world.words[word].0);
            texts
                .iter()
                .any(|text| words_of(text).any(|it| it == *word))
        };
        let sent = self.app.drafts.handed.values();
        let sent = sent.flat_map(|it| words_of(&it.text)).map(str::to_owned);
        let sent = sent.filter(|word| self.twice.contains(word) && !there(self, word));
        let sent: Vec<String> = sent.collect();
        what(&mut self.app);
        let back = sent.into_iter().filter(|word| there(self, word));
        let back: Vec<String> = back.collect();
        self.in_view.extend(back);
    }

    pub(super) fn hear_next(&mut self) -> bool {
        self.the_file_comes_first();
        let Some(event) = self.events.pop_front() else {
            return false;
        };
        self.hear(event);
        true
    }

    pub(super) fn hear_of_a_draft(&mut self) -> bool {
        if self.on_the_way.is_empty() {
            return false;
        }
        let at = self.dice.below(self.on_the_way.len());
        let event = self.on_the_way.swap_remove(at);
        self.hear_a_draft(event);
        true
    }

    /// The session that has read it is told of first. (Without anything that waited it makes no
    /// difference.)
    pub(super) fn hear_a_draft(&mut self, event: MatrixEvent) {
        let begins = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedIn { .. });
        while self.waiting.is_some() && self.events.iter().any(begins) {
            self.hear_next();
        }
        self.hear(event);
    }

    /// A tick, for the stored drafts that wait for a pause in the typing.
    pub(super) fn late_ones_come(&mut self) {
        self.may_give_back(App::hear_late_drafts);
        self.one_of_two(&[]);
        self.drain();
    }

    /// What the terminal's loop does each time around (`PendingDraftsIo::start_requested`).
    pub(super) fn turn(&mut self) {
        self.notice(false);
        self.late_ones_come();
        if self.change.is_none() {
            self.change = self.app.take_pending_drafts_left();
        }
    }
}
