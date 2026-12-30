//! Sessions begin and end: the worker crashes, the password is asked for, the store is gone, or somebody
//! else logs in for a while.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::worker::First;
use super::{Dice, End, Fate, OF_BOB, ROOMS, World, saved, words_of};
use crate::app::drafts::Scope;
use crate::app::drafts::late::{ME, listed};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget};

impl World {
    /// A session begins: the app hears of it, and of the rooms, which may be few at first.
    pub(super) fn log_in(&mut self, calm: bool) {
        self.firsts.clear();
        self.on_the_way.clear();
        // The list of a session that goes on never loses a room.
        for room in ROOMS {
            if !self.listed.contains(&room) && (calm || !self.dice.one_in(3)) {
                self.listed.push(room);
            }
        }
        self.known = self.listed.clone();
        for room in ROOMS {
            if !self.known.contains(&room) && self.dice.one_in(2) {
                self.known.push(room);
            }
        }
        self.what_waited_comes_back(calm);
        self.events.push_back(MatrixEvent::LoggedIn {
            user_id: ME.to_owned(),
        });
        self.tell_rooms();
    }

    pub(super) fn tell_rooms(&mut self) {
        if !self.listed.is_empty() {
            let rooms = self.listed.iter().map(|id| listed(id)).collect();
            self.events.push_back(MatrixEvent::Rooms(rooms));
        }
    }

    /// The worker ends where it is: some of what it was told is done, the rest never. Gives what
    /// it knew of the stored drafts.
    fn worker_ends(&mut self) -> HashMap<Scope, First> {
        for _ in 0..self.dice.below(self.queue.len() + 1) {
            self.work();
        }
        self.queue.clear();
        // It was in the middle of the last one, and nobody hears what became of that.
        let unsaid = match self.dice.one_in(3) {
            true => self.events.pop_back(),
            false => None,
        };
        if matches!(unsaid, Some(MatrixEvent::DraftsKept { .. })) {
            self.nobody_hears_what_is_kept();
        }
        while !self.on_the_way.is_empty() && self.dice.one_in(2) {
            let event = self.on_the_way.swap_remove(0);
            self.hear_a_draft(event);
        }
        while self.hear_next() {}
        self.queue.clear();
        self.on_the_way.clear();
        self.out.clear();
        std::mem::take(&mut self.firsts)
    }

    /// The session ends as a stored draft is on its way to the app: it cannot tell then what it
    /// wrote below that from the draft itself, neither when the next one has both, nor when
    /// what it wrote was sent or deleted since. (Only of what this session has written: what
    /// was there before it, also of the user's own, is known.)
    pub(super) fn below_the_unknown(&mut self, firsts: &HashMap<Scope, First>) {
        for scope in self.untold(firsts) {
            self.below_an_unknown(&scope, &firsts[&scope]);
        }
    }

    fn untold(&self, firsts: &HashMap<Scope, First>) -> Vec<Scope> {
        let untold = firsts.iter().filter(|(scope, first)| {
            first.text.is_some() && !self.app.drafts.told.contains(*scope)
        });
        untold.map(|(scope, _)| scope.clone()).collect()
    }

    fn below_an_unknown(&mut self, scope: &Scope, first: &First) {
        let above: HashSet<&str> = words_of(&first.read).collect();
        let held = self.store.get(scope).map(String::as_str);
        let ours = words_of(held.unwrap_or_default()).filter(|word| !above.contains(word));
        let ours: Vec<String> = ours.map(str::to_owned).collect();
        self.may_return.extend(ours.iter().cloned());
        self.below_unknown.extend(ours.iter().cloned());
        self.may_double.extend(ours);
    }

    /// The worker crashes, or begins anew.
    pub(super) fn worker_goes(&mut self) {
        let firsts = self.worker_ends();
        self.below_the_unknown(&firsts);
        self.up = false;
        self.restarting = self.app.worker_live() && self.dice.one_in(3);
        if self.restarting {
            self.told(MatrixEvent::SessionRestarting);
        } else {
            self.may_give_back(|app| app.on_worker_crashed(true));
        }
    }

    pub(super) fn worker_is_back(&mut self) {
        self.worker_begins();
        self.log_in(false);
    }

    /// The worker that was gone runs again, and has not said yet whether the session is good.
    fn worker_begins(&mut self) {
        if !std::mem::take(&mut self.restarting) {
            let (handle, commands) = MatrixHandle::for_test();
            self.app.attach_worker(handle);
            self.commands = commands;
        }
        self.up = true;
    }

    /// The session ends by itself, also right after the worker came back. If it did for good
    /// (`NeedLogin`), its store goes with it. So it does if the password gives a new device.
    pub(super) fn must_log_in_again(&mut self, end: End) {
        let new_device = |dice: &mut Dice| end == End::Password && dice.one_in(2);
        let new_device = self.devices.as_mut().is_some_and(new_device);
        let new_store = new_device || end == End::ForGood;
        let mut firsts = HashMap::new();
        if !self.up {
            self.worker_begins();
        } else if self.app.worker_live() {
            firsts = self.worker_ends();
        }
        let untold = self.untold(&firsts);
        // What it says of its own end cannot always be written.
        let marked = !self.waiting_rolls(8);
        self.queue.clear();
        // (What it says of its store before all else is heard, however soon the end comes.)
        for event in std::mem::take(&mut self.events) {
            if matches!(event, MatrixEvent::DraftsCameBack { .. }) {
                self.told(event);
            }
        }
        self.on_the_way.clear();
        self.firsts.clear();
        if new_store {
            let app = Self::scopes().map(|scope| self.texts_of(&scope));
            let stored = self.app.drafts.stored.values();
            let has: HashSet<&str> = app
                .iter()
                .flatten()
                .chain(stored)
                .flat_map(|text| words_of(text))
                .collect();
            // (They go on to the next session, but for a thread that no list names.)
            let named = |scope: &Scope| {
                let listed = scope.1.is_none() || self.list.contains(scope);
                marked && listed || self.note.places.contains(scope)
            };
            let goes_on = |scope: &Scope| self.waiting.is_some() && named(scope);
            for (_, text) in self.store.iter().filter(|(scope, _)| !goes_on(scope)) {
                for word in words_of(text).filter(|word| !has.contains(word)) {
                    // The app was never told of it.
                    let fate = &mut self.words.get_mut(word).expect("a word").1;
                    if *fate == Fate::Written {
                        *fate = Fate::Open;
                    }
                }
            }
            let store = std::mem::take(&mut self.store);
            if self.waiting.is_some() {
                self.set_aside(store, marked);
            }
        }
        if new_device {
            self.steps.push("  on a new device".to_owned());
        }
        self.told(match end {
            End::ForGood => MatrixEvent::NeedLogin {
                reason: Some("session expired".to_owned()),
            },
            End::Blocked => MatrixEvent::Blocked {
                hold: crate::matrix::Hold::Unreadable,
                reason: "not now".to_owned(),
            },
            End::Password => MatrixEvent::NeedReauth {
                target: ReauthTarget {
                    homeserver: "https://example.org".into(),
                    user_id: ME.into(),
                    device_id: "DEV1".into(),
                    kind: ReauthKind::Password,
                    client_id: None,
                },
                reason: "session expired".into(),
            },
        });
        self.drain();
        if new_device {
            self.the_old_store_gives_nothing();
        }
        self.confirmed.clear();
        if end != End::Blocked {
            self.last_drafts(new_store, marked, &firsts);
        }
        self.queue.clear();
        for scope in untold {
            if !new_store && !self.confirmed.contains_key(&scope) {
                self.below_an_unknown(&scope, &firsts[&scope]);
            }
        }
        if new_store && self.waiting.is_some() {
            self.sent_and_still_a_draft();
        }
        self.app.modal = None;
        self.session = false;
        // The rooms come anew.
        self.listed.clear();
        if end == End::ForGood && self.waiting_rolls(6) {
            self.another_account();
        }
    }

    /// The app is told that the password is asked for, not that the store is gone: so it keeps for
    /// certain only what was not stored yet. (What was stored last it may have still, but writes it
    /// into no file.) What the store does not give, for it could not be written there that it is to,
    /// is lost.
    fn the_old_store_gives_nothing(&mut self) {
        let Some(aside) = self.asides.last() else {
            return;
        };
        let given: HashSet<Scope> = aside.drafts().map(|(scope, _)| scope).collect();
        let lost = aside.store.iter().filter(|(it, _)| !given.contains(*it));
        let lost: Vec<(Scope, String)> =
            lost.map(|(it, text)| (it.clone(), text.clone())).collect();
        for (scope, text) in lost {
            let kept = self.app.offline_drafts.by_owner.values();
            let kept = kept.filter_map(|bucket| bucket.dirty.get(&scope));
            let kept = kept.map(|draft| draft.text.clone()).collect::<String>();
            for word in words_of(&text).filter(|word| !words_of(&kept).any(|it| it == *word)) {
                let fate = &mut self.words.get_mut(word).expect("a word").1;
                if *fate == Fate::Written {
                    *fate = Fate::Open;
                }
            }
        }
    }

    /// Somebody else logs in here in between, and begins a message: nothing of all this is theirs,
    /// and nothing of it goes because of what their store has.
    fn another_account(&mut self) {
        const BOB: &str = "@bob:x";
        self.steps.push("another account".to_owned());
        // (The worker's answer comes before any login. Later it is no other.)
        let late = self.waiting_rolls(2);
        while !late && self.hear_next() {}
        // (Nobody reads the drafts file for the first one any more, if that was not done yet, nor
        // tells it what became of a draft it has.)
        if !self.app.offline_drafts.is_file_applied_for(ME) {
            let drafts = self.file.iter().flat_map(|file| &file.drafts);
            let words = drafts.clone().flat_map(|draft| words_of(&draft.text));
            let gone = words.filter(|word| self.words[*word].1 != Fate::Written);
            self.may_return.extend(gone.map(str::to_owned));
            // (Nor does the app know then what the first one was shown before that file: what it
            // keeps of it is as if it was theirs, and stays beside the file's.)
            for draft in drafts {
                let scope = (draft.room_id.clone(), draft.thread.clone());
                let kept = self.kept_of(&scope);
                let kept: HashSet<&str> = kept.iter().flat_map(|text| words_of(text)).collect();
                let twice = words_of(&draft.text).filter(|word| kept.contains(word));
                self.may_double.extend(twice.map(str::to_owned));
            }
        }
        self.told(MatrixEvent::LoggedIn {
            user_id: BOB.to_owned(),
        });
        let rooms = ROOMS.iter().map(|id| listed(id)).collect();
        self.told(MatrixEvent::Rooms(rooms));
        self.app.after_a_pause();
        for scope in Self::scopes() {
            self.open(&scope);
            let here = [
                self.app.composer.text().to_owned(),
                self.app.waiting_draft(&scope).unwrap_or_default(),
                self.app.attach.stashed(&scope).to_owned(),
            ];
            if let Some(word) = here.iter().flat_map(|text| words_of(text)).next() {
                self.fail(&format!("{word} is shown to another account"));
            }
        }
        self.type_text(OF_BOB);
        self.app.save_idle_draft(Duration::ZERO);
        while self.hear_next() {}
        self.told(MatrixEvent::NeedLogin { reason: None });
        self.drain();
        let queue = std::mem::take(&mut self.queue);
        if !queue.iter().filter_map(saved).any(|text| text == OF_BOB) {
            self.fail("the other account's draft is not stored");
        }
        for command in queue {
            let last = match &command {
                MatrixCmd::KeepDrafts { drafts, .. } => &drafts[..],
                _ => &[],
            };
            let texts = last.iter().map(|draft| &*draft.text).chain(saved(&command));
            if let Some(word) = texts.flat_map(words_of).next() {
                self.fail(&format!("{word} is stored for another account"));
            }
        }
        self.told(MatrixEvent::DraftsKept {
            user_id: BOB.to_owned(),
            places: Self::scopes().into(),
            noted: false,
        });
        self.queue.clear();
        self.app.modal = None;
    }

    /// The worker writes the last of the drafts into the store of the session that has just
    /// ended, as far as it can, and says which that has for certain (`matrix::drafts::last::put`,
    /// `matrix::ended`).
    fn last_drafts(&mut self, new_store: bool, marked: bool, firsts: &HashMap<Scope, First>) {
        let last = self.queue.iter().find_map(|command| match command {
            MatrixCmd::KeepDrafts { drafts, .. } => Some(drafts.clone()),
            _ => None,
        });
        let last = last.unwrap_or_default();
        self.in_file.clear();
        if !self.app.offline_drafts.is_file_applied_for(ME) {
            let files = self.file.iter().chain(&self.change);
            let drafts = files.flat_map(|file| &file.drafts);
            let words = drafts.flat_map(|draft| words_of(&draft.text));
            self.in_file = words.map(str::to_owned).collect();
        }
        if new_store && self.waiting.is_none() {
            return;
        }
        let list_fails = self.full || self.waiting_rolls(12);
        let refused: Vec<bool> = last
            .iter()
            .map(|_| self.full || self.waiting_rolls(12))
            .collect();
        // (The time may be up as one of them is being written.)
        let slow = self.waiting_rolls(8);
        let in_time = match self.waiting.as_mut().filter(|_| slow) {
            Some(dice) => dice.below(last.len() + 1),
            None => last.len(),
        };
        let (store, list) = match (new_store, self.asides.last_mut()) {
            (true, Some(aside)) => (&mut aside.store, &mut aside.list),
            _ => (&mut self.store, &mut self.list),
        };
        let mut texts = Vec::new();
        let mut now = list.clone();
        for draft in last {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let there = store.get(&scope).cloned().unwrap_or_default();
            let first = firsts.get(&scope).and_then(|first| first.text.as_ref());
            let (told, below) = (draft.text.clone(), draft.below_stored);
            let text = draft.stored(first.unwrap_or(&there));
            match text.trim().is_empty() {
                true => now.remove(&scope),
                false => now.insert(scope.clone()),
            };
            texts.push((scope, told, text, below));
        }
        let listed = now == *list || !list_fails;
        if listed {
            *list = now;
        }
        let mut confirmed = HashMap::new();
        let mut not_said = Vec::new();
        for (at, (scope, told, text, below)) in texts.into_iter().enumerate() {
            let gone = text.trim().is_empty();
            let as_told = store.get(&scope) == Some(&text);
            // (What the app has kept since an earlier end is below what came back from there. If
            // the user has changed it before that was told, it is there in both forms.)
            if below && !as_told {
                let there = store.get(&scope).map_or("", String::as_str);
                let there: HashSet<&str> = words_of(there).collect();
                let twice = words_of(&told).filter(|word| there.contains(word));
                let twice = twice.filter(|word| self.unsaid.contains(*word));
                let twice: Vec<String> = twice.map(str::to_owned).collect();
                self.may_return.extend(twice.iter().cloned());
                self.may_double.extend(twice);
            }
            let written = as_told || at <= in_time && !refused[at];
            if written && !as_told {
                store.insert(scope.clone(), text);
            }
            if written && at < in_time && marked && (gone || listed) {
                confirmed.insert(scope, (told, below && !new_store));
            } else {
                let there = store.get(&scope).cloned().unwrap_or_default();
                not_said.push((there, (told, below && !new_store)));
            }
        }
        for (there, told) in not_said {
            self.is_kept_unsaid(&there, &told);
        }
        self.steps.push(format!("  the store has: {confirmed:?}"));
        if !confirmed.is_empty() {
            self.events.push_back(MatrixEvent::DraftsKept {
                user_id: ME.to_owned(),
                places: confirmed.keys().cloned().collect(),
                noted: false,
            });
        }
        self.confirmed = confirmed;
    }

    /// The store has `there`, and the app does not hear what became of what it `told` last: so it
    /// keeps that too. Below what the same store has (`goes_on`) it may be there twice, as soon as
    /// the user changes it; what goes in the place of that is there once. And what the user has
    /// sent or deleted comes back, if the store still has it.
    fn is_kept_unsaid(&mut self, there: &str, (told, goes_on): &(String, bool)) {
        self.unsaid.extend(words_of(told).map(str::to_owned));
        let told = words_of(told).filter(|_| *goes_on);
        let told: HashSet<&str> = told.collect();
        for word in words_of(there) {
            let gone = [Fate::Sent, Fate::Deleted].contains(&self.words[word].1);
            if gone || told.contains(word) {
                self.may_return.insert(word.to_owned());
            }
            if told.contains(word) {
                self.may_double.insert(word.to_owned());
            }
        }
    }

    /// The worker's answer to the last drafts is lost: it is as if it had not been able to say
    /// that the store has them.
    pub(super) fn nobody_hears_what_is_kept(&mut self) {
        for (scope, told) in std::mem::take(&mut self.confirmed) {
            let old = self.asides.last().map(|aside| &aside.store);
            let there = self.store.get(&scope);
            let there = there.or_else(|| old?.get(&scope)).cloned();
            self.is_kept_unsaid(&there.unwrap_or_default(), &told);
        }
    }
}
