//! The store of a session that has ended for good is set aside, and the next one takes what waited in
//! it (`matrix::waited`). Each part of that may fail here.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use anyhow::{Result, anyhow};
use futures::FutureExt as _;

use super::{Dice, Fate, World, listing, words_of};
use crate::app::drafts::Scope;
use crate::app::drafts::late::ME;
use crate::matrix::waited::{CameBack, Found, Look, Note, Place, Stores, bring_back};
use crate::matrix::{MatrixEvent, below_stored};

/// The store of a session that has ended for good, set aside at the next login.
pub(super) struct Aside {
    pub(super) name: String,
    /// What waited in it to be sent.
    waited: Vec<(Scope, String)>,
    /// Its drafts, and the places it names as those that have one.
    pub(super) store: HashMap<Scope, String>,
    pub(super) list: HashSet<Scope>,
    note: Note,
    /// It says of itself that its drafts are the last there were. (It may be of an older build,
    /// or that could not be written.)
    gives_drafts: bool,
    marked: bool,
    /// Its database is not there any more.
    gone: bool,
}

impl Aside {
    /// The drafts it gives, in the order of their places. (That of a thread nobody finds that is
    /// not named.)
    pub(super) fn drafts(&self) -> impl Iterator<Item = (Scope, String)> {
        let found = |scope: &Scope| {
            let listed = scope.1.is_none() || self.list.contains(scope);
            self.gives_drafts && listed || self.note.places.contains(scope)
        };
        let places = World::scopes()
            .into_iter()
            .filter(move |scope| found(scope));
        let drafts = places.filter_map(|scope| {
            let draft = self.store.get(&scope)?.clone();
            Some((scope, draft))
        });
        drafts.filter(|(_, draft)| !draft.trim().is_empty())
    }

    /// Everything that comes back from it.
    fn texts(&self) -> Vec<(Scope, String)> {
        self.waited.iter().cloned().chain(self.drafts()).collect()
    }

    /// The drafts it does not name: with very many rooms a start may not come to them.
    fn unnamed(&self) -> Vec<(Scope, String)> {
        let named = |scope: &Scope| self.list.contains(scope) || self.note.places.contains(scope);
        self.drafts().filter(|(scope, _)| !named(scope)).collect()
    }
}

/// The words of these stores.
fn words_in<'a>(asides: impl Iterator<Item = &'a Aside>) -> HashSet<String> {
    let mut words = HashSet::new();
    for (_, text) in asides.flat_map(Aside::texts) {
        words.extend(words_of(&text).map(str::to_owned));
    }
    words
}

/// What the start of a session works on (`matrix::waited`). Each part of that may fail.
struct Shelf<'a> {
    dice: RefCell<&'a mut Dice>,
    /// See [`World::cuts`].
    cuts: RefCell<Option<&'a mut Dice>>,
    /// This start is over: nothing that it does now comes into the store.
    over: Cell<bool>,
    calm: bool,
    full: bool,
    asides: RefCell<&'a mut Vec<Aside>>,
    note: RefCell<&'a mut Note>,
    store: RefCell<&'a mut HashMap<Scope, String>>,
    list: RefCell<&'a mut HashSet<Scope>>,
    /// Which stores this start could not read, and which it did.
    unreadable: RefCell<Vec<String>>,
    found: RefCell<Vec<String>>,
}

impl Shelf<'_> {
    fn fails(&self, one_in: usize) -> bool {
        !self.calm && self.dice.borrow_mut().one_in(one_in)
    }

    fn cut_rolls(&self, one_in: usize) -> bool {
        let mut cuts = self.cuts.borrow_mut();
        !self.calm && cuts.as_mut().is_some_and(|dice| dice.one_in(one_in))
    }

    /// Whether this start was cut short, here or before.
    fn is_over(&self) -> bool {
        self.over.set(self.over.get() || self.cut_rolls(16));
        self.over.get()
    }
}

impl Stores for Shelf<'_> {
    type Aside = (usize, String);

    async fn asides(&self) -> Vec<(usize, String)> {
        let asides = self.asides.borrow();
        let left = asides.iter().enumerate().filter(|(_, aside)| !aside.marked);
        left.map(|(at, aside)| (at, aside.name.clone())).collect()
    }

    fn name<'a>(&self, (_, name): &'a (usize, String)) -> &'a str {
        name
    }

    async fn look_into(&self, (at, _): &(usize, String), rest: Option<&str>) -> Look {
        if self.fails(12) {
            return Look::TookTooLong;
        }
        let aside = &mut self.asides.borrow_mut()[*at];
        aside.gone |= self.cut_rolls(8);
        if aside.gone {
            self.unreadable.borrow_mut().push(aside.name.clone());
            return Look::Gone;
        }
        if self.fails(12) {
            self.unreadable.borrow_mut().push(aside.name.clone());
            return Look::Unreadable;
        }
        self.found.borrow_mut().push(aside.name.clone());
        let texts = aside.waited.clone();
        if rest.is_some() {
            return Look::Found(Box::new(Found {
                texts,
                drafts: aside.unnamed(),
                only_drafts: true,
                ..Found::default()
            }));
        }
        let mut drafts: Vec<(Scope, String)> = aside.drafts().collect();
        let asked_to = self.fails(8).then(String::new);
        if asked_to.is_some() {
            let unnamed = aside.unnamed();
            drafts.retain(|draft| !unnamed.contains(draft));
        }
        Look::Found(Box::new(Found {
            texts,
            drafts,
            asked_to,
            rest: aside.note.rest.clone(),
            untold: aside.note.untold.clone(),
            taken: aside.note.taken.clone(),
            ..Found::default()
        }))
    }

    async fn mark(&self, (at, _): &(usize, String)) {
        if !self.is_over() && !self.fails(5) {
            self.asides.borrow_mut()[*at].marked = true;
        }
    }

    async fn note(&self) -> Result<Note> {
        match self.fails(20) {
            true => Err(anyhow!("no")),
            false => Ok(self.note.borrow().clone()),
        }
    }

    async fn write_note(&self, note: &Note) -> Result<()> {
        // (The one before the drafts says nothing new of the older stores. That it cannot be written
        // is up to the other dice.)
        let (taken, rest) = {
            let before = self.note.borrow();
            (before.taken == note.taken, before.rest == note.rest)
        };
        let fails = match taken && rest {
            true => self.cut_rolls(5),
            false => self.fails(5),
        };
        if self.is_over() || fails {
            return Err(anyhow!("no"));
        }
        **self.note.borrow_mut() = note.clone();
        Ok(())
    }

    async fn draft(&self, place: &Place) -> Result<String> {
        if self.cut_rolls(8) {
            return Err(anyhow!("no"));
        }
        Ok(self.store.borrow().get(place).cloned().unwrap_or_default())
    }

    async fn list(&self, places: &[&Place]) -> Result<()> {
        if self.is_over() || self.full || self.fails(12) {
            return Err(anyhow!("no"));
        }
        let places = places.iter().map(|place| (*place).clone());
        self.list.borrow_mut().extend(places);
        Ok(())
    }

    async fn write_draft(&self, place: &Place, text: String) -> Result<()> {
        if self.is_over() || self.full || self.fails(12) {
            return Err(anyhow!("no"));
        }
        assert!(self.list.borrow().contains(place), "it is not named yet");
        self.store.borrow_mut().insert(place.clone(), text);
        Ok(())
    }

    fn fenced(&self) -> bool {
        self.is_over()
    }
}

impl World {
    /// Whether one in `n` times; never without [`Self::waiting`].
    pub(super) fn waiting_rolls(&mut self, n: usize) -> bool {
        self.waiting.as_mut().is_some_and(|dice| dice.one_in(n))
    }

    /// The same of [`Self::cuts`].
    pub(super) fn cut_rolls(&mut self, n: usize) -> bool {
        self.cuts.as_mut().is_some_and(|dice| dice.one_in(n))
    }

    /// The store of a session that has ended for good is set aside, and messages wait in it.
    pub(super) fn set_aside(&mut self, store: HashMap<Scope, String>, gives_drafts: bool) {
        let mut waited = Vec::new();
        for scope in Self::scopes() {
            while self.waiting_rolls(2) {
                waited.push((scope.clone(), self.word(&scope)));
            }
        }
        // Some of those the user has sent do, too.
        for (scope, words) in std::mem::take(&mut self.sent) {
            let sent = |word: &String| self.words[word].1 == Fate::Sent;
            if words.iter().all(sent) && self.waiting_rolls(2) {
                let there = self.texts_of(&scope).join(" ");
                for word in &words {
                    self.words.get_mut(word).expect("a word").1 = Fate::Written;
                    if !words_of(&there).any(|it| it == word) {
                        // (Nobody has seen it where it comes back.)
                        self.in_view.remove(word);
                    }
                    if self.may_return.contains(word) {
                        self.may_double.insert(word.clone());
                    }
                }
                waited.push((scope, words.join(" ")));
            }
        }
        let aside = Aside {
            name: format!("aside {}", self.asides.len()),
            waited,
            store,
            list: std::mem::take(&mut self.list),
            note: std::mem::take(&mut self.note),
            gives_drafts,
            marked: false,
            gone: false,
        };
        let drafts: Vec<(Scope, String)> = aside.drafts().collect();
        self.steps
            .push(format!("  waited: {}", listing(&aside.waited)));
        self.steps
            .push(format!("  drafts set aside: {}", listing(&drafts)));
        self.asides.push(aside);
    }

    /// It was sent, and is in the draft of the store set aside last as well, which was to be
    /// stored without it, and could not be.
    pub(super) fn sent_and_still_a_draft(&mut self) {
        let Some(aside) = self.asides.last() else {
            return;
        };
        let drafts = aside.drafts();
        let drafts = drafts.filter(|(scope, _)| !self.confirmed.contains_key(scope));
        let drafts: Vec<String> = drafts.map(|(_, text)| text).collect();
        let drafts: HashSet<&str> = drafts.iter().flat_map(|text| words_of(text)).collect();
        let waited = aside.waited.iter().flat_map(|(_, text)| words_of(text));
        let both = waited.filter(|word| drafts.contains(word));
        let both: Vec<String> = both.map(str::to_owned).collect();
        self.may_double.extend(both.iter().cloned());
        self.may_return.extend(both);
    }

    /// The start of a session, before the app hears of it. Whether it came to its end.
    pub(super) fn what_waited_comes_back(&mut self, calm: bool) -> bool {
        let Some(mut dice) = self.waiting.take() else {
            return true;
        };
        let gone: Vec<bool> = self.asides.iter().map(|aside| aside.gone).collect();
        let shelf = Shelf {
            dice: RefCell::new(&mut dice),
            cuts: RefCell::new(self.cuts.as_mut()),
            over: Cell::new(false),
            calm,
            full: self.full,
            asides: RefCell::new(&mut self.asides),
            note: RefCell::new(&mut self.note),
            store: RefCell::new(&mut self.store),
            list: RefCell::new(&mut self.list),
            unreadable: RefCell::default(),
            found: RefCell::default(),
        };
        let taken = bring_back(&shelf).now_or_never();
        let taken = taken.expect("nothing here waits");
        let (unreadable, found) = (shelf.unreadable.take(), shelf.found.take());
        let over = shelf.over.get();
        self.waiting = Some(dice);
        let of_asides = words_in(self.asides.iter());
        let mut said = Vec::new();
        for CameBack { places, note } in taken.came_back {
            // (Also what was there already as the start looked for it.)
            let there = places.iter().flatten();
            let there = there.filter_map(|scope| self.store.get(scope));
            let brought = there.flat_map(|text| words_of(text));
            let brought = brought.filter(|word| of_asides.contains(*word));
            self.brought.extend(brought.map(str::to_owned));
            said.push(places.clone());
            // (None: it cannot say where.)
            let anywhere = || Self::scopes().into();
            if self.is_news(note) {
                self.come_above_what_is_kept(&places.clone().unwrap_or_else(anywhere));
            }
            self.events
                .push_back(MatrixEvent::DraftsCameBack { places, note });
        }
        self.come_again(&unreadable, &found);
        let left: Vec<_> = self.left_aside().map(|aside| &aside.name).collect();
        let said = format!(
            "  drafts came back: {said:?}, taken {:?}, left {left:?}, the store {:?}",
            self.note.taken, self.store
        );
        self.steps.push(said);
        // (What a start has taken from there before is in the store, and stays. What is not may be in
        // the app still: that lets go of what the older store had, for all it knows.)
        let asides = self.asides.iter().zip(gone);
        let gone = asides.filter(|(aside, before)| aside.gone && !before);
        let gone: Vec<&Aside> = gone.map(|(aside, _)| aside).collect();
        if !gone.is_empty() {
            let names: Vec<&str> = gone.iter().map(|aside| aside.name.as_str()).collect();
            self.steps.push(format!("  gone: {names:?}"));
            let there = self.in_the_stores();
            let mut lost = words_in(gone.into_iter());
            // Nobody can say any more that they came from there. If the drafts file has not been
            // changed since, it is newer than they are for all a start can tell.
            self.brought.retain(|word| !lost.contains(word));
            if !self.app.offline_drafts.is_file_applied_for(ME) {
                self.the_file_is_behind();
            }
            lost.retain(|word| !there.contains(word));
            self.only_open(|word| lost.contains(word));
        }
        !over
    }

    /// Whether a start says by `note` what the app has not heard: else all it knows of the drafts
    /// there holds on.
    pub(super) fn is_news(&self, note: Option<u64>) -> bool {
        note.is_none() || note != self.app.offline_drafts.note_heard
    }

    /// The notice of what waited is on the screen, some time after the app has its rooms, and no
    /// start says it again (`app::waited`).
    pub(super) fn notice(&mut self, calm: bool) {
        let listed = !self.app.rooms.is_empty() && self.events.is_empty();
        let may = self.up && self.session && listed && self.app.offline_drafts.file_is_settled();
        if may && (calm || self.waiting_rolls(3)) {
            self.note.untold = None;
        }
    }

    /// What is still to come from a store set aside.
    pub(super) fn still_to_come(&self, aside: &Aside) -> Vec<(Scope, String)> {
        let of = |note: &Note| note.rest.contains_key(&aside.name);
        let rest = of(&self.note) || self.asides.iter().any(|other| of(&other.note));
        match rest {
            true => aside.unnamed(),
            false => aside.texts(),
        }
    }

    /// The stores that a start still looks into, if nothing is in its way.
    /// (None of one that is gone.)
    pub(super) fn left_aside(&self) -> impl Iterator<Item = &Aside> {
        let taken = |by: &Note, aside: &Aside| {
            by.taken.contains(&aside.name) && !by.rest.contains_key(&aside.name)
        };
        self.asides.iter().filter(move |aside| {
            let others = self.asides.iter();
            let mut others = others.filter(|it| !it.marked && !it.gone && !taken(&self.note, it));
            !aside.marked
                && !aside.gone
                && !taken(&self.note, aside)
                && !others.any(|it| taken(&it.note, aside))
        })
    }

    /// Everything that is kept for `places` goes below what the store has now. Where it is
    /// another version of what is there (it was not stored any more as the session ended, or
    /// the drafts file has it), both stay.
    fn come_above_what_is_kept(&mut self, places: &[Place]) {
        for scope in places {
            let stored = self.store.get(scope).cloned().unwrap_or_default();
            // The app has let go of it, or does as it hears that, which it does before this.
            let confirmed = self.confirmed.get(scope).map(|(text, _)| text);
            let unmerged = &self.app.offline_drafts.unmerged_file;
            let files = self.file.iter().chain(&self.change);
            let files = files.flat_map(|file| &file.drafts);
            let files = files.chain(unmerged.iter().flat_map(|(_, drafts)| drafts));
            let files = files.filter(|it| (&it.room_id, &it.thread) == (&scope.0, &scope.1));
            let files = files.map(|it| self.but_confirmed(scope, &it.text));
            let files: Vec<String> = files.collect();
            let kept = self.texts_of(scope).into_iter();
            let kept = kept.filter(|text| Some(text) != confirmed).chain(files);
            let others = kept.filter(|text| below_stored(&stored, text) != stored);
            let others: Vec<String> = others.collect();
            for word in words_of(&stored) {
                let gone = match self.words[word].1 {
                    Fate::Sent | Fate::Deleted => confirmed.is_none(),
                    Fate::Replaced => true,
                    Fate::Written | Fate::Open => false,
                };
                let twice = others
                    .iter()
                    .any(|text| words_of(text).any(|it| it == word));
                if gone || twice {
                    self.may_return.insert(word.to_owned());
                }
                if twice {
                    self.may_double.insert(word.to_owned());
                }
            }
        }
    }

    /// `text`, which the app or its file has for `scope`, without the draft that only the store has
    /// from now on, where that is above or below a text of its own. If it is in there all the same,
    /// it must not come back twice.
    pub(super) fn but_confirmed(&self, scope: &Scope, text: &str) -> String {
        let confirmed = self.confirmed.get(scope);
        let Some((whole, _)) = confirmed.filter(|(it, _)| !it.is_empty()) else {
            return text.to_owned();
        };
        let mut own: Vec<&str> = text.split("\n\n").collect();
        let whole: Vec<&str> = whole.split("\n\n").collect();
        if own.starts_with(&whole) {
            own.drain(..whole.len());
        } else if own.ends_with(&whole) {
            own.truncate(own.len() - whole.len());
        }
        own.join("\n\n")
    }

    /// What a start could not finish the next one does again: until then the user has some of
    /// it here already, to change it, to send it or to delete it. `unreadable` and `found`: the
    /// stores this start could not read, and those it did.
    fn come_again(&mut self, unreadable: &[String], found: &[String]) {
        let mut again: Vec<String> = Vec::new();
        let taken = |aside: &Aside| {
            let note = &self.note;
            note.taken.contains(&aside.name) && !note.rest.contains_key(&aside.name)
        };
        let left = |aside: &&Aside| !aside.marked && !taken(aside);
        for aside in self.asides.iter().filter(left) {
            let still = match aside.gone {
                true => Vec::new(),
                false => self.still_to_come(aside),
            };
            for (scope, text) in still {
                let mut here = self.texts_of(&scope);
                here.extend(self.store.get(&scope).cloned());
                let files = self.file.iter().chain(&self.change);
                here.extend(files.flat_map(|it| &it.drafts).map(|it| it.text.clone()));
                let here: HashSet<&str> = here.iter().flat_map(|text| words_of(text)).collect();
                let here = words_of(&text).filter(|word| here.contains(word));
                again.extend(here.map(str::to_owned));
            }
            // Only this one knew that those were done with, and it could not be read, while they
            // were.
            if !unreadable.contains(&aside.name) {
                continue;
            }
            let known = |it: &&Aside| aside.note.taken.contains(&it.name);
            let others = self.asides.iter().filter(known);
            for other in others.filter(|other| found.contains(&other.name)) {
                let texts = other.texts();
                let words = texts.iter().flat_map(|(_, text)| words_of(text));
                again.extend(words.map(str::to_owned));
            }
        }
        self.may_return.extend(again.iter().cloned());
        self.may_double.extend(again);
    }
}
