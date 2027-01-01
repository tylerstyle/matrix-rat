//! `pending-drafts.json`: it is read before the app hears of a login, and changed while everything else
//! goes on, and a quit writes into it what no worker has.

use std::collections::HashSet;

use super::{Fate, World, new_app, saved, words_of};
use crate::app::drafts::late::ME;
use crate::app::drafts::{PendingDraft, PendingDraftsFile, PendingDraftsLoad, Scope};
use crate::matrix::{MatrixEvent, below_stored};

impl World {
    fn write_file(&mut self, file: PendingDraftsFile) {
        self.file = (!file.drafts.is_empty()).then_some(file);
    }

    pub(super) fn change_file(&mut self) {
        if let Some(change) = self.change.take() {
            self.write_file(change);
        }
    }

    fn load(&self, user: &str) -> PendingDraftsLoad {
        match &self.file {
            None => PendingDraftsLoad::Missing,
            Some(file) if file.owner == user => PendingDraftsLoad::Ready(file.drafts.clone()),
            Some(_) => PendingDraftsLoad::OtherOwner,
        }
    }

    /// The worker's next news is a login, and the app is to have the file before it hears of that:
    /// it is read as soon as nothing changes it any more (`PendingDraftsIo::start_requested`).
    pub(super) fn the_file_comes_first(&mut self) {
        let next = self.events.front();
        let user = next.and_then(|next| self.app.drafts_file_before(next));
        if let Some(user) = user.map(str::to_owned) {
            self.change_file();
            self.change = self.app.take_pending_drafts_left();
            self.change_file();
            self.file_is_read_for(&user);
        }
    }

    pub(super) fn file_is_read_for(&mut self, user: &str) {
        let loaded = self.load(user);
        self.app.drafts_file_was_read(user, Some(loaded));
    }

    /// The app hears of a login, and puts the drafts of the file where they belong.
    pub(super) fn logs_in(&mut self, event: MatrixEvent) {
        self.session = true;
        let read = self.app.offline_drafts.unmerged_file.clone();
        if let Some((_, drafts)) = &read {
            self.file_comes(drafts);
        }
        self.told(event);
        self.drain();
        if read.is_some() {
            self.file_is_beside_what_came_back();
        }
    }

    /// Everything the app has of the conversation `scope`, each text by itself.
    pub(super) fn texts_of(&self, scope: &Scope) -> Vec<String> {
        let mut texts = self.kept_of(scope);
        let handed = self.app.drafts.handed.values();
        let handed = handed.filter(|it| it.scope == *scope);
        texts.extend(handed.map(|it| it.text.clone()));
        texts
    }

    /// The same without the messages that are on their way.
    pub(super) fn kept_of(&self, scope: &Scope) -> Vec<String> {
        let app = &self.app;
        let mut texts = vec![app.attach.stashed(scope).to_owned()];
        if app.attach_scope().as_ref() == Some(scope) {
            texts.push(app.composer.text().to_owned());
            texts.extend(app.edit_stash.clone());
        }
        texts.extend(app.waiting_draft(scope));
        texts.extend(app.drafts.aside.get(scope).map(|aside| aside.text.clone()));
        for bucket in app.offline_drafts.by_owner.values() {
            let kept = [bucket.dirty.get(scope), bucket.resend_only.get(scope)];
            texts.extend(kept.into_iter().flatten().map(|draft| draft.text.clone()));
            texts.extend(bucket.pending_restore.get(scope).cloned());
        }
        texts
    }

    /// The text of the drafts file comes to what this run has. Where the user has changed
    /// nothing it takes the place of the stored one, and every word is there once. Else both
    /// stay: what is in both may be there twice, and what the user has sent or deleted of the
    /// file's since is back. So does a stored draft that was to be replaced.
    fn file_comes(&mut self, drafts: &[PendingDraft]) {
        for draft in drafts {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            // (Then it is what became of it that stays.)
            let kept = &self.app.offline_drafts;
            if kept.was_stored_before(ME, &scope, &draft.text) {
                continue;
            }
            if !draft.below_stored {
                self.older_ones_go(&scope);
            }
            let stored = self.store.get(&scope).cloned();
            if draft.below_stored && !self.app.drafts.told.contains(&scope) {
                // (Nor does the app know then that the store has it already. What a store has
                // for certain is in no file.)
                let confirmed = self.confirmed.get(&scope).map(|(text, _)| text.as_str());
                let confirmed: HashSet<&str> = words_of(confirmed.unwrap_or_default()).collect();
                let twice = words_of(stored.as_deref().unwrap_or_default());
                let twice = twice.filter(|word| words_of(&draft.text).any(|it| it == *word));
                let twice = twice.filter(|word| !confirmed.contains(word));
                let twice: Vec<String> = twice.map(str::to_owned).collect();
                self.may_return.extend(twice.iter().cloned());
                self.may_double.extend(twice);
            }
            let aside = self.app.drafts.aside.contains_key(&scope);
            let stashed = !self.app.attach.stashed(&scope).is_empty();
            let editing = self.editing() && self.app.attach_scope().as_ref() == Some(&scope);
            if !(self.changed.contains_key(&scope) || aside || stashed || editing) {
                continue;
            }
            let mut there = self.texts_of(&scope);
            there.extend(stored);
            let there: HashSet<&str> = there.iter().flat_map(|text| words_of(text)).collect();
            for word in words_of(&draft.text) {
                if there.contains(word) {
                    self.may_double.insert(word.to_owned());
                }
                if self.words[word].1 != Fate::Written {
                    self.may_return.insert(word.to_owned());
                }
            }
            for word in there {
                let fate = &mut self.words.get_mut(word).expect("a word").1;
                if *fate == Fate::Replaced && !draft.below_stored {
                    *fate = Fate::Open;
                }
            }
        }
    }

    /// The text of the drafts file was put to what the app has.
    fn file_is_beside_what_came_back(&mut self) {
        for scope in Self::scopes() {
            self.beside_what_came_back(&scope, &[]);
        }
    }

    /// What the app has for `scope` was changed, by the user or by the drafts file, while the
    /// store's draft, where something came back, is not told yet; or while the app has not even
    /// heard that something did. An earlier version of it may be a part of that, and the app
    /// cannot know: where the two are not the same any more, both stay, and what the user has
    /// sent or deleted of it (`gone`) comes back.
    pub(super) fn beside_what_came_back(&mut self, scope: &Scope, gone: &[String]) {
        let app = &self.app;
        let unheard = self.events.iter().any(|event| {
            matches!(event, MatrixEvent::DraftsCameBack { places, note }
                if self.is_news(*note)
                    && places.as_ref().is_none_or(|places| places.contains(scope)))
        });
        let untold = app.offline_drafts.may_have_its_own(scope) && !app.drafts.told.contains(scope);
        if self.waiting.is_none() || !(unheard || untold) {
            return;
        }
        let Some(stored) = self.store.get(scope) else {
            return;
        };
        let held: HashSet<&str> = words_of(stored).collect();
        let gone = gone.iter().filter(|word| held.contains(word.as_str()));
        self.may_return.extend(gone.cloned());
        // (Also what is on its way into the store, or was written for the next start.)
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let file = file.filter(|it| (&it.room_id, &it.thread) == (&scope.0, &scope.1));
        let there = self.queue.iter().filter_map(saved).map(str::to_owned);
        let there = there.chain(file.map(|it| it.text.clone()));
        let there = there.chain(self.texts_of(scope));
        let there = there.map(|text| self.but_confirmed(scope, &text));
        let others: Vec<String> = there
            .filter(|text| below_stored(stored, text) != *stored)
            .collect();
        let twice = others.iter().flat_map(|text| words_of(text));
        let twice = twice.filter(|word| held.contains(word));
        let twice: Vec<String> = twice.map(str::to_owned).collect();
        self.may_return.extend(twice.iter().cloned());
        self.may_double.extend(twice);
    }

    /// The file takes the place of the stored draft at the top of the composer. With that goes
    /// what this run had written below it before the worker went: the user has it as they left
    /// it since, or has taken that away, and this is the older one of the two.
    fn older_ones_go(&mut self, scope: &Scope) {
        let Some(unseen) = self.app.unseen_draft_in_composer() else {
            return;
        };
        if self.app.attach_scope().as_ref() != Some(scope) {
            return;
        }
        let stored = self.app.drafts.unseen.as_ref().map_or(0, |it| it.stored);
        let left = &self.app.composer.text()[stored..];
        let left: HashSet<&str> = words_of(left).collect();
        for word in words_of(&unseen[..stored]) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            let older = self.below_unknown.contains(word) && !left.contains(word);
            if *fate == Fate::Written && older {
                *fate = Fate::Open;
            }
        }
    }

    /// `words` were sent or deleted: of one that was there twice, the other may be left.
    pub(super) fn one_of_two(&mut self, words: &[String]) {
        for word in words {
            if self.may_double.contains(word) {
                let texts = self.texts_of(&self.words[word].0);
                if texts.iter().any(|text| words_of(text).any(|it| it == word)) {
                    self.may_return.insert(word.clone());
                }
            }
        }
    }

    /// The app is closed (`finish_drafts_and_worker_at_quit`), and started again.
    pub(super) fn quit(&mut self, calm: bool) {
        if self.dice.one_in(2) {
            self.the_file_comes_first();
        }
        self.change_file();
        // (Read for a login that the app does not hear of any more.)
        if let Some((_, drafts)) = self.app.offline_drafts.unmerged_file.clone() {
            self.file_comes(&drafts);
        }
        if let Some(owner) = self.app.pending_drafts_to_read_before_quit()
            && let PendingDraftsLoad::Ready(drafts) = self.load(&owner)
        {
            self.file_comes(&drafts);
            self.app.keep_unmerged_pending_drafts(&owner, drafts);
            self.drain();
            self.tell_all();
        }
        if let Some(file) = self.app.take_unsaved_drafts_for_quit() {
            self.write_file(file);
        }
        self.file_is_beside_what_came_back();
        self.tell_all();
        if self.up {
            while self.app.texts_out() && (self.work() | self.hear_next()) {}
            self.app.shut_down_worker();
            self.drain();
            if self.session {
                while self.work() {}
            }
            let firsts = std::mem::take(&mut self.firsts);
            self.below_the_unknown(&firsts);
            while let Some(event) = self.events.pop_front() {
                match event {
                    MatrixEvent::DraftSaved { .. } | MatrixEvent::DraftNotSaved { .. } => {
                        self.app.on_matrix(event);
                    }
                    // (Unless the worker took too long: then it is as if nothing was kept.)
                    MatrixEvent::DraftsKept { .. } => match self.waiting_rolls(4) {
                        true => self.nobody_hears_what_is_kept(),
                        false => self.app.on_matrix(event),
                    },
                    _ => {}
                }
            }
        }
        if let Some(left) = self.app.take_pending_drafts_at_close() {
            self.write_file(left);
        }
        self.only_a_part_is_in_the_file();
        self.newer_in_the_file();
        self.tell_all();
        self.begins_anew(calm);
    }

    /// The program is killed, or its page loaded anew. What was written last is in no store, and the
    /// drafts file is as it was.
    pub(super) fn is_killed(&mut self) {
        if self.up && self.session {
            while !self.queue.is_empty() && !self.cut_rolls(3) {
                self.work();
            }
        }
        if self.cut_rolls(2) {
            self.change_file();
        }
        self.confirmed.clear();
        let there = self.on_the_disk();
        self.only_open(|word| !there.contains(word));
        for (word, (_, fate)) in &self.words {
            if matches!(fate, Fate::Sent | Fate::Deleted) && there.contains(word) {
                self.may_return.insert(word.clone());
            }
        }
        // (A run that has not read it yet has put nothing into the store that it knows nothing of.)
        if self.app.offline_drafts.is_file_applied_for(ME) {
            self.the_file_is_behind();
        }
        self.only_a_part_is_in_the_file();
        self.tell_all();
        self.begins_anew(false);
    }

    /// The killed run had not read the file yet, or not changed it since: the store may have newer
    /// drafts than the file knows of. Its text takes the place of them, or goes below them, where an
    /// earlier form of it is there already. What a start has brought back from an older store is not
    /// of that run, and stays all the same.
    fn the_file_is_behind(&mut self) {
        let drafts = self.file.iter().flat_map(|file| &file.drafts);
        let (mut newer, mut twice) = (HashSet::new(), HashSet::new());
        for draft in drafts {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let stored = self.store.get(&scope).map_or("", String::as_str);
            let here: HashSet<&str> = words_of(&draft.text).collect();
            let (both, others): (Vec<&str>, Vec<&str>) =
                words_of(stored).partition(|word| here.contains(word));
            if !draft.below_stored {
                newer.extend(others.into_iter().map(str::to_owned));
            } else if !crate::app::drafts::holds(stored, &draft.text) {
                twice.extend(both.into_iter().map(str::to_owned));
            }
        }
        newer.retain(|word| !self.brought.contains(word));
        self.only_open(|word| newer.contains(word));
        self.may_double.extend(twice.iter().cloned());
        self.may_return.extend(twice);
    }

    fn begins_anew(&mut self, calm: bool) {
        (self.app, self.commands) = new_app();
        self.up = true;
        self.restarting = false;
        self.session = false;
        self.queue.clear();
        self.events.clear();
        self.out.clear();
        self.change = None;
        self.in_view.clear();
        self.changed.clear();
        self.listed.clear();
        self.full &= !calm;
        self.log_in(calm);
    }

    /// The user took a part of a stored draft away, and only the drafts file knows. The next
    /// start cannot tell that from a file whose text was stored, and written on, before it
    /// could be removed: it keeps the longer one.
    fn only_a_part_is_in_the_file(&mut self) {
        let drafts = self.file.iter().flat_map(|file| &file.drafts);
        for draft in drafts.filter(|draft| !draft.below_stored) {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let stored = self.store.get(&scope).map_or("", String::as_str);
            if crate::app::drafts::holds(stored, &draft.text) {
                let left: HashSet<&str> = words_of(&draft.text).collect();
                let gone = words_of(stored).filter(|word| !left.contains(word));
                self.may_return.extend(gone.map(str::to_owned));
            }
        }
    }

    /// What was sent or deleted and is in the store all the same goes once the file is read.
    fn newer_in_the_file(&mut self) {
        let drafts = self.file.iter().flat_map(|file| &file.drafts);
        for draft in drafts.filter(|draft| !draft.below_stored) {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let stored = self.store.get(&scope).map_or("", String::as_str);
            for word in words_of(stored) {
                let fate = &mut self.words.get_mut(word).expect("a word").1;
                if matches!(fate, Fate::Sent | Fate::Deleted) {
                    *fate = Fate::Replaced;
                }
            }
        }
    }
}
