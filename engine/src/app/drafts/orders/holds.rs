//! What must be true whatever has happened: every word that was neither sent nor deleted is somewhere,
//! once, and in its own conversation.

use std::collections::HashSet;

use super::{End, Fate, World, listing, saved, words_of};
use crate::app::drafts::{PendingDraftsLoad, Scope};
use crate::matrix::{MatrixCmd, MatrixEvent};

/// The number of a draft that is to be stored.
fn number(command: &MatrixCmd) -> Option<u64> {
    match command {
        MatrixCmd::InThread { command, .. } => number(command),
        MatrixCmd::SaveDraft { save, .. } => Some(*save),
        _ => None,
    }
}

impl World {
    /// Where the app says that all is stored, a start from nothing but the store and the file
    /// has every word that was neither sent nor deleted: also while an answer of the store is on
    /// its way, that it has refused one.
    pub(super) fn stored_is_stored(&self) {
        if !self.app.drafts_stored() {
            return;
        }
        let mut places: Vec<&str> = self.store.values().map(String::as_str).collect();
        let files = self.file.iter().chain(&self.change);
        places.extend(files.flat_map(|file| &file.drafts).map(|it| &*it.text));
        places.extend(self.queue.iter().filter_map(saved));
        let out = self.app.drafts.handed.values();
        places.extend(out.map(|it| it.text.as_str()));
        let aside = self.left_aside();
        let aside: Vec<_> = aside.flat_map(|aside| self.still_to_come(aside)).collect();
        places.extend(aside.iter().map(|(_, text)| text.as_str()));
        let there: HashSet<&str> = places.into_iter().flat_map(words_of).collect();
        let mut words = self.words.iter();
        let only_here =
            words.find(|(word, (_, fate))| *fate == Fate::Written && !there.contains(&***word));
        if let Some((word, _)) = only_here {
            self.fail(&format!("{word} is said to be stored, and is not"));
        }
    }

    /// The app waits for no answer that nobody gives: for each one a draft is still with the worker, or
    /// what that says of it is on its way.
    pub(super) fn who_is_asked_answers(&self) {
        if !self.up || !self.session || !self.app.worker_live() {
            return;
        }
        let asked = self.queue.iter().filter_map(number);
        let said = self.events.iter().filter_map(|event| match event {
            MatrixEvent::DraftSaved { save, .. } | MatrixEvent::DraftNotSaved { save, .. } => {
                Some(*save)
            }
            _ => None,
        });
        let comes: HashSet<u64> = asked.chain(said).collect();
        let waits = self.app.offline_drafts.unanswered();
        if let Some(save) = waits.into_iter().find(|save| !comes.contains(save)) {
            self.fail(&format!("the app waits for an answer to {save} for ever"));
        }
    }

    /// What waits for a command, and was never in view, is known to be unseen: else it would
    /// go with the command, or be sent with what that is made into.
    pub(super) fn unseen_is_known(&mut self) {
        self.app.note_unseen_draft();
        let app = &self.app;
        for scope in Self::scopes() {
            let open = app.drafts.unseen.iter().filter(|it| it.scope == scope);
            let unseen = open.chain(app.drafts.unseen_elsewhere.get(&scope));
            let unseen: Vec<&str> = unseen.flat_map(|it| words_of(&it.text)).collect();
            let aside = app.drafts.aside.get(&scope);
            let aside = aside.map_or("", |aside| aside.text.as_str());
            let waits = words_of(aside).chain(words_of(app.attach.stashed(&scope)));
            let mut hidden =
                waits.filter(|word| !self.in_view.contains(*word) && !unseen.contains(word));
            if let Some(word) = hidden.next() {
                self.fail(&format!("{word} waits, and is not known to be unseen"));
            }
        }
    }

    pub(super) fn what_there_is(&self) -> String {
        let app = &self.app;
        let open = app.attach_scope();
        let aside = app.drafts.aside.iter().map(|it| (&it.0.0, &it.1.text));
        let caption = open.as_ref().map(|scope| app.attach.stashed(scope));
        let unseen = app.drafts.unseen.as_ref();
        let unseen = unseen.map(|it| (&it.text, it.stored, it.shown.is_some()));
        let dirty = app
            .offline_drafts
            .by_owner
            .values()
            .flat_map(|it| &it.dirty);
        let dirty = dirty.map(|it| (&it.0.0, &it.1.text, it.1.below_stored));
        let later = app.offline_drafts.by_owner.values();
        let again = later.clone().flat_map(|it| &it.resend_only);
        let later = later.flat_map(|it| &it.pending_restore);
        let later: Vec<_> = later.map(|it| (&it.0.0, it.1)).collect();
        let again: Vec<_> = again.map(|it| (&it.0.0, &it.1.text)).collect();
        let ours: Vec<_> = app.drafts.sent_by_us.keys().map(|scope| &scope.0).collect();
        let refused: Vec<_> = app.drafts.unsaved.keys().map(|scope| &scope.0).collect();
        let waits = app.offline_drafts.file_waits.iter();
        let waits = waits.map(|it| (&it.0.0, &it.1.text, it.1.below_stored));
        let (aside, dirty, waits): (Vec<_>, Vec<_>, Vec<_>) =
            (aside.collect(), dirty.collect(), waits.collect());
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let file: Vec<_> = file.map(|it| (&it.room_id, &it.text)).collect();
        format!(
            "    {open:?} {:?}, unseen {unseen:?}, caption {caption:?}, aside {aside:?}, \
             offline {dirty:?}, again {again:?}, not listed {later:?}, refused {refused:?}, ours {ours:?}, \
             full {}, waits {waits:?}, told {:?}, store {:?}, file {file:?}",
            app.composer.text(),
            self.full,
            app.drafts.told,
            self.store,
        )
    }

    /// Every word that was neither sent nor deleted is somewhere.
    pub(super) fn nothing_is_lost(&mut self) {
        let there = self.everywhere();
        let lost = self
            .words
            .iter()
            .find(|(word, (_, fate))| *fate == Fate::Written && !there.contains(word.as_str()))
            .map(|(word, _)| word.clone());
        if let Some(word) = lost {
            self.fail(&format!("{word} is nowhere"));
        }
    }

    /// Of the words `which` that are neither sent nor deleted nobody can tell any more whether they
    /// are there.
    pub(super) fn only_open(&mut self, which: impl Fn(&str) -> bool) {
        for (word, (_, fate)) in &mut self.words {
            if *fate == Fate::Written && which(word) {
                *fate = Fate::Open;
            }
        }
    }

    /// The words that the store has, or an older one that a start still looks into.
    pub(super) fn in_the_stores(&self) -> HashSet<String> {
        let aside = self.left_aside();
        let aside = aside.flat_map(|aside| self.still_to_come(aside));
        let texts = aside.map(|(_, text)| text);
        let texts: Vec<String> = texts.chain(self.store.values().cloned()).collect();
        let words = texts.iter().flat_map(|text| words_of(text));
        words.map(str::to_owned).collect()
    }

    /// The words that are there without the app and its worker.
    pub(super) fn on_the_disk(&self) -> HashSet<String> {
        let files = self.file.iter().flat_map(|file| &file.drafts);
        let words = files.flat_map(|draft| words_of(&draft.text));
        let mut there = self.in_the_stores();
        there.extend(words.map(str::to_owned));
        there
    }

    /// All the words that are there.
    pub(super) fn everywhere(&self) -> HashSet<String> {
        let app = &self.app;
        let mut places: Vec<String> = vec![
            app.composer.text().to_owned(),
            app.edit_stash.clone().unwrap_or_default(),
        ];
        for scope in Self::scopes() {
            places.extend(app.waiting_draft(&scope));
            places.push(app.attach.stashed(&scope).to_owned());
        }
        places.extend(app.drafts.aside.values().map(|aside| aside.text.clone()));
        places.extend(app.drafts.handed.values().map(|out| out.text.clone()));
        let kept = &app.offline_drafts;
        for bucket in kept.by_owner.values() {
            places.extend(bucket.dirty.values().map(|draft| draft.text.clone()));
            places.extend(bucket.resend_only.values().map(|draft| draft.text.clone()));
            places.extend(bucket.pending_restore.values().cloned());
        }
        places.extend(kept.file_waits.values().map(|draft| draft.text.clone()));
        let read = match &self.read {
            Some((_, PendingDraftsLoad::Ready(drafts))) => &drafts[..],
            _ => &[],
        };
        let unmerged = kept.unmerged_file.iter().flat_map(|(_, drafts)| drafts);
        let files = self.file.iter().chain(&self.change);
        let drafts = files.flat_map(|file| &file.drafts).chain(read);
        places.extend(drafts.chain(unmerged).map(|draft| draft.text.clone()));
        places.extend(self.queue.iter().filter_map(saved).map(str::to_owned));
        let words = places.iter().flat_map(|text| words_of(text));
        let mut there = self.on_the_disk();
        there.extend(words.map(str::to_owned));
        there
    }

    /// What the user finds in each conversation at a start in which all goes well.
    fn found_at_a_calm_start(&mut self) -> Vec<(Scope, String)> {
        self.steps.push("quit, and a calm start".to_owned());
        self.quit(true);
        self.settle();
        self.notice(true);
        let mut found = Vec::new();
        for scope in Self::scopes() {
            if !self.open(&scope) {
                self.fail(&format!("{scope:?} cannot be opened"));
            }
            self.settle();
            let mut text = self.app.composer.text().to_owned();
            if let Some(aside) = self.app.drafts.aside.get(&scope) {
                text = crate::app::drafts::above(&aside.text, &text);
            }
            text = crate::app::drafts::above(self.app.attach.stashed(&scope), &text);
            found.push((scope, text));
        }
        found
    }

    /// Each word is in the draft of its own conversation, once.
    pub(super) fn all_is_there(&mut self) {
        if self.misses && self.session && self.waiting_rolls(2) {
            self.steps.push("log in again".to_owned());
            self.must_log_in_again(End::Password);
        }
        let found = self.found_at_a_calm_start();
        self.steps.push(format!("found: {}", listing(&found)));
        for (word, (home, fate)) in self.words.clone() {
            for (scope, text) in &found {
                let times = words_of(text).filter(|there| **there == word).count();
                let least = usize::from(fate == Fate::Written);
                let gone = matches!(fate, Fate::Sent | Fate::Deleted | Fate::Replaced);
                let right = match times {
                    0 => least == 0 || *scope != home,
                    _ if *scope != home => false,
                    1 => !gone || self.may_return.contains(&word),
                    _ => {
                        self.may_double.contains(&word)
                            && (!gone || self.may_return.contains(&word))
                    }
                };
                if !right {
                    let what = match times {
                        0 => "lost",
                        1 => "there",
                        _ => "doubled",
                    };
                    let own = match *scope == home {
                        true => "its own conversation",
                        false => "another conversation",
                    };
                    self.fail(&format!("{word}, {fate:?}, is {what} in {own}"));
                }
            }
        }
        if self.file.is_some() {
            self.fail("the drafts file stays");
        }
        if let Some(aside) = self.left_aside().next() {
            self.fail(&format!("{} was not looked into", aside.name));
        }
        // (A command that is written beside a draft is not kept, nor is an `/upload` at all: one
        // may be left of a text that was below it.)
        let again = self.found_at_a_calm_start();
        let words = |found: &[(Scope, String)]| -> Vec<Vec<String>> {
            let written = |word: &&str| self.words[*word].1 == Fate::Written;
            let is_kept = |text: &&str| crate::upload::command_argument(text).is_none();
            let each = found
                .iter()
                .map(|(_, text)| Some(text.as_str()).filter(is_kept));
            let each = each.map(|text| words_of(text.unwrap_or_default()).filter(written));
            each.map(|words| words.map(str::to_owned).collect())
                .collect()
        };
        if words(&again) != words(&found) {
            self.steps.push(format!("then: {}", listing(&again)));
            self.fail("another text at the next start");
        }
    }
}
