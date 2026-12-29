//! What happens to drafts in orders nobody thought of: the user, the worker, its store, the
//! drafts file and the end of a session take turns by the dice. Every word that is written is
//! one of its own, so that it can be told what became of it.
//!
//! What is not in it: a logout, a room that is left (its drafts go with it), files that are
//! attached, a drafts file that cannot be read, and a process that is killed (but for what an
//! earlier one has left). Another account writes one draft, and is seen to have nothing of all
//! this.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::FutureExt as _;
use tokio::sync::mpsc::UnboundedReceiver;

use super::aside::is_slash_command;
use super::late::{ME, listed};
use super::offline::OfflineDraft;
use super::{
    App, ComposeMode, PendingDraft, PendingDraftsFile, PendingDraftsLoad, Scope, starts_with_slash,
};
use crate::action::{Action, Pane};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::waited::{Found, Look, Note, Place, Stores, bring_back};
use crate::matrix::{
    ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, below_stored,
};
use crate::modal::Modal;
use crate::model::{ItemRef, Message};

const ROOMS: [&str; 2] = ["!a:x", "!b:x"];
const ROOT: &str = "$e0";
/// What another account writes.
const OF_BOB: &str = "of another account";

/// Numbers that are the same at every run (splitmix64).
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.roll() % n as u64).expect("it is below n")
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// What became of a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// Neither sent nor deleted.
    Written,
    /// The send queue has it, and the app knows.
    Sent,
    /// The user deleted it, or gave up the command it was in.
    Deleted,
    /// The app cannot know whether it was sent (the worker went before it said so), or it was
    /// given to a command: it may be there or not.
    Open,
    /// It is in the store, and an earlier run left another text for it in the drafts file.
    /// Should the user see it before the file is read, it is theirs again.
    Replaced,
}

/// How a session ends by itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// The password is asked for, and the same session goes on.
    Password,
    /// So it does once the store can be opened.
    Blocked,
    ForGood,
}

/// What becomes of the store of a session that ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ends {
    /// Nothing waits in it, and what it has is gone with it.
    WithNothing,
    /// See [`World::waiting`].
    WhatWaits,
    /// So it is, and see [`World::devices`].
    OnNewDevices,
}

/// What the worker knows of the stored draft of a conversation (`matrix::drafts::First`).
#[derive(Default)]
struct First {
    text: Option<String>,
    /// All that was there as the session read it first, whosever it is.
    read: String,
    told: bool,
    asked: bool,
}

impl First {
    fn reads(&mut self, held: String) {
        if self.text.is_none() {
            self.read.clone_from(&held);
            self.text = Some(held);
        }
    }
}

/// The store of a session that has ended for good, set aside at the next login.
struct Aside {
    name: String,
    /// What waited in it to be sent.
    waited: Vec<(Scope, String)>,
    /// Its drafts, and the places it names as those that have one.
    store: HashMap<Scope, String>,
    list: HashSet<Scope>,
    note: Note,
    /// It says of itself that its drafts are the last there were. (It may be of an older build,
    /// or that could not be written.)
    gives_drafts: bool,
    marked: bool,
}

impl Aside {
    /// The drafts it gives, in the order of their places. (That of a thread nobody finds that is
    /// not named.)
    fn drafts(&self) -> impl Iterator<Item = (Scope, String)> {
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

/// What the start of a session works on (`matrix::waited`). Each part of that may fail.
struct Shelf<'a> {
    dice: RefCell<&'a mut Dice>,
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
        let aside = &self.asides.borrow()[*at];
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
        if !self.fails(5) {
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
        if self.fails(5) {
            return Err(anyhow!("no"));
        }
        **self.note.borrow_mut() = note.clone();
        Ok(())
    }

    async fn draft(&self, place: &Place) -> Result<String> {
        Ok(self.store.borrow().get(place).cloned().unwrap_or_default())
    }

    async fn list(&self, places: &[&Place]) -> Result<()> {
        if self.full || self.fails(12) {
            return Err(anyhow!("no"));
        }
        let places = places.iter().map(|place| (*place).clone());
        self.list.borrow_mut().extend(places);
        Ok(())
    }

    async fn write_draft(&self, place: &Place, text: String) -> Result<()> {
        if self.full || self.fails(12) {
            return Err(anyhow!("no"));
        }
        assert!(self.list.borrow().contains(place), "it is not named yet");
        self.store.borrow_mut().insert(place.clone(), text);
        Ok(())
    }

    fn fenced(&self) -> bool {
        false
    }
}

struct World {
    dice: Dice,
    /// The worker is quick: mostly all it was told is done before anything else happens.
    quick: bool,
    /// The user types into the browser's text field: a stored draft waits for a pause then.
    field: bool,
    /// The user begins with a command more often than others do.
    commands_often: bool,
    /// As a session ends for good, messages wait to be sent. They become drafts in the store of
    /// the next one, by `matrix::waited` itself, as soon as that finds nothing in its way. With
    /// dice of their own.
    waiting: Option<Dice>,
    /// The password for a session that has ended may give another one, on a new device: that has a
    /// store of its own, and nobody says so to the app. With dice of their own, too.
    devices: Option<Dice>,
    /// The user misses what waited, sessions end for good more often, and the drafts file is
    /// read late.
    misses: bool,
    /// The stores of the sessions that ended for good, the oldest first.
    asides: Vec<Aside>,
    /// What the store says of what it has from those.
    note: Note,
    /// The messages of this session that went into the send queue.
    sent: Vec<(Scope, Vec<String>)>,
    /// The drafts that the store of the session that ended last has for certain, as the app had
    /// them: of these there is no other copy, so none of their words may ever be there twice. And
    /// whether the same session goes on with what each was put below.
    confirmed: HashMap<Scope, (String, bool)>,
    /// What the store holds is in the drafts file as well. That is read soon, and the store
    /// tells its draft late, and takes nothing at first.
    from_both: bool,
    /// What was done so far, for the message of a failure; and what there was after it.
    steps: Vec<String>,
    tell: bool,
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,

    /// The worker runs, and the session is logged in.
    up: bool,
    /// It does not, but only begins the session anew (`SessionRestarting`).
    restarting: bool,
    session: bool,
    /// What it was told and has not done.
    queue: VecDeque<MatrixCmd>,
    /// What it said and the app has not heard.
    events: VecDeque<MatrixEvent>,
    /// Stored drafts that were read for the app, each by a task of its own.
    on_the_way: Vec<MatrixEvent>,
    store: HashMap<Scope, String>,
    /// The places it names as those that have a draft (`matrix::drafts::list`).
    list: HashSet<Scope>,
    firsts: HashMap<Scope, First>,
    /// The store takes nothing.
    full: bool,
    /// The rooms the client has, and those of them that are in the list already.
    known: Vec<&'static str>,
    listed: Vec<&'static str>,

    /// `pending-drafts.json`, what it is being changed to, and a read of it.
    file: Option<PendingDraftsFile>,
    change: Option<PendingDraftsFile>,
    reading: Option<String>,
    read: Option<(String, PendingDraftsLoad)>,

    words: BTreeMap<String, (Scope, Fate)>,
    /// The words the user has seen since the app was started: typed, opened, or in the
    /// composer for a while.
    in_view: HashSet<String>,
    /// The conversations whose draft the user has changed since the app was started.
    changed: HashSet<Scope>,
    /// Words that may be there twice: the user has changed a draft for which the drafts file
    /// has a text with them as well, or they are in the store below a draft that the app was
    /// not told before the worker went, so that it cannot know they are.
    may_double: HashSet<String>,
    /// What the drafts file had as the session ended, if that was not read yet: another version of
    /// one of them, perhaps.
    in_file: HashSet<String>,
    /// The app has kept these though the store had them, for nobody had said so.
    unsaid: HashSet<String>,
    /// The last kind of them by itself ([`Self::below_the_unknown`]): of these alone the copy at
    /// the top of the composer may go ([`Self::older_ones_go`]).
    below_unknown: HashSet<String>,
    /// Words that may be back though they were sent or deleted: a text of the drafts file,
    /// which the app reads only later, has them; or only a part of a stored draft was deleted,
    /// and nobody but the file knows.
    may_return: HashSet<String>,
    /// Words the user has written and sent though the same text was there already, unseen: in
    /// the store, or in the drafts file. What became of each of the two cannot be told, but
    /// the unseen one is not to be sent or deleted.
    twice: HashSet<String>,
    out: HashMap<u64, Vec<String>>,
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter(|word| {
        word.strip_prefix('w')
            .is_some_and(|n| n.parse::<u32>().is_ok())
    })
}

/// The draft that `command` has the worker store.
fn saved(command: &MatrixCmd) -> Option<&str> {
    match command {
        MatrixCmd::InThread { command, .. } => saved(command),
        MatrixCmd::SaveDraft { text, .. } => Some(text),
        _ => None,
    }
}

fn listing(found: &[(Scope, String)]) -> String {
    let each = found.iter().map(|((room, thread), text)| {
        let thread = thread.as_deref().unwrap_or_default();
        format!("{room}{thread}: {text:?}")
    });
    each.collect::<Vec<_>>().join(", ")
}

fn new_app() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        &crate::config::Config::default(),
        Box::new(crate::storage::MemStorage::default()),
        Box::new(crate::probes::TestProbes::default()),
        Some(handle),
        crate::theme::ColorScheme::Dark,
    );
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    (app, commands)
}

impl World {
    fn new(seed: u64, tell: bool, field: bool, ends: Ends) -> Self {
        let (app, commands) = new_app();
        let mut dice = Dice(seed);
        let mut world = Self {
            // (By dice of their own, `field` and `ends` change nothing else.)
            quick: dice.one_in(2),
            field,
            waiting: (ends != Ends::WithNothing).then_some(Dice(!seed)),
            devices: (ends == Ends::OnNewDevices).then_some(Dice(seed.rotate_left(32))),
            misses: false,
            asides: Vec::new(),
            note: Note::default(),
            sent: Vec::new(),
            confirmed: HashMap::new(),
            commands_often: false,
            from_both: false,
            dice,
            steps: Vec::new(),
            tell,
            app,
            commands,
            up: true,
            restarting: false,
            session: false,
            queue: VecDeque::new(),
            events: VecDeque::new(),
            on_the_way: Vec::new(),
            store: HashMap::new(),
            list: HashSet::new(),
            firsts: HashMap::new(),
            full: false,
            known: Vec::new(),
            listed: Vec::new(),
            file: None,
            change: None,
            reading: None,
            read: None,
            words: BTreeMap::new(),
            in_view: HashSet::new(),
            changed: HashSet::new(),
            may_double: HashSet::new(),
            in_file: HashSet::new(),
            unsaid: HashSet::new(),
            below_unknown: HashSet::new(),
            may_return: HashSet::new(),
            twice: HashSet::new(),
            out: HashMap::new(),
        };
        world.from_both = world.dice.one_in(6);
        world.quick &= !world.from_both;
        world.commands_often = world.from_both || world.dice.one_in(3);
        world.full = world.dice.one_in(if world.from_both { 2 } else { 8 });
        world.earlier_runs();
        // A session of a build that knew nothing of this, or a store that did not open yet.
        if world.waiting_rolls(3) {
            // (That has a draft which was sent since.)
            let scope = &Self::scopes()[0];
            let sent = world.word(scope);
            world.words.get_mut(&sent).expect("a word").1 = Fate::Sent;
            let list = std::mem::replace(&mut world.list, [scope.clone()].into());
            world.set_aside([(scope.clone(), sent)].into(), false);
            world.list = list;
        }
        world.misses = world.waiting_rolls(4);
        world.log_in(false);
        world
    }

    /// What earlier runs of the app have left in the store and in the drafts file.
    fn earlier_runs(&mut self) {
        let mut file = HashMap::new();
        for scope in Self::scopes() {
            if self.dice.one_in(2) {
                let word = self.word(&scope);
                self.store.insert(scope.clone(), word);
            }
            if self.dice.one_in(2) {
                let below_stored = self.dice.one_in(2) || self.from_both;
                let stored = self.store.get(&scope).cloned().unwrap_or_default();
                let which = if self.from_both { 3 } else { 7 };
                let text = match self.dice.below(which) {
                    // It was deleted, or typed and deleted.
                    0 => String::new(),
                    // It was stored, and the run was killed before the file was removed.
                    1 | 2 => stored.clone(),
                    // The stored one was in view, and was written on.
                    3 | 4 if !below_stored && !stored.is_empty() => {
                        format!("{stored} {}", self.word(&scope))
                    }
                    // Or there is something else instead.
                    _ => self.word(&scope),
                };
                if !below_stored && !words_of(&text).any(|word| word == stored) {
                    for word in words_of(&stored) {
                        self.words.get_mut(word).expect("a word").1 = Fate::Replaced;
                    }
                }
                file.insert(scope, OfflineDraft { text, below_stored });
            }
        }
        if !file.is_empty() {
            self.file = Some(PendingDraftsFile::new(ME.to_owned(), file));
        }
        // (Or a build that kept no list had stored them.)
        if !self.waiting_rolls(4) {
            self.list = self.store.keys().cloned().collect();
        }
        let store = &self.store;
        self.steps.push(format!("the store: {store:?}"));
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let file = file.map(|it| (&it.room_id, &it.thread, &it.text, it.below_stored));
        let file: Vec<_> = file.collect();
        self.steps.push(format!("the file: {file:?}"));
    }

    /// Whether one in `n` times; never without [`Self::waiting`].
    fn waiting_rolls(&mut self, n: usize) -> bool {
        self.waiting.as_mut().is_some_and(|dice| dice.one_in(n))
    }

    /// A new word that is written in `scope`.
    fn word(&mut self, scope: &Scope) -> String {
        let word = format!("w{}", self.words.len());
        self.words
            .insert(word.clone(), (scope.clone(), Fate::Written));
        word
    }

    // ----- the worker --------------------------------------------------------------

    /// A session begins: the app hears of it, and of the rooms, which may be few at first.
    fn log_in(&mut self, calm: bool) {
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

    /// The store of a session that has ended for good is set aside, and messages wait in it.
    fn set_aside(&mut self, store: HashMap<Scope, String>, gives_drafts: bool) {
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
    fn sent_and_still_a_draft(&mut self) {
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

    /// The start of a session, before the app hears of it.
    fn what_waited_comes_back(&mut self, calm: bool) {
        let Some(mut dice) = self.waiting.take() else {
            return;
        };
        let shelf = Shelf {
            dice: RefCell::new(&mut dice),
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
        let (came_back, note) = (taken.came_back, taken.note);
        let (unreadable, found) = (shelf.unreadable.take(), shelf.found.take());
        self.waiting = Some(dice);
        // (None: it cannot say where.)
        let places = came_back.clone().unwrap_or_else(|| Self::scopes().into());
        if !places.is_empty() {
            self.come_above_what_is_kept(&places);
            self.events.push_back(MatrixEvent::DraftsCameBack {
                places: came_back.clone(),
                note,
            });
        }
        self.come_again(&unreadable, &found);
        let left: Vec<_> = self.left_aside().map(|aside| &aside.name).collect();
        let said = format!(
            "  drafts came back: {came_back:?}, taken {:?}, left {left:?}, the store {:?}",
            self.note.taken, self.store
        );
        self.steps.push(said);
    }

    /// The notice of what waited is on the screen, some time after the app has its rooms, and no
    /// start says it again (`app::waited`).
    fn notice(&mut self, calm: bool) {
        let listed = !self.app.rooms.is_empty() && self.events.is_empty();
        let may = self.up && self.session && listed && self.app.offline_drafts.file_is_settled();
        if may && (calm || self.waiting_rolls(3)) {
            self.note.untold = None;
        }
    }

    /// What is still to come from a store set aside.
    fn still_to_come(&self, aside: &Aside) -> Vec<(Scope, String)> {
        let of = |note: &Note| note.rest.contains_key(&aside.name);
        let rest = of(&self.note) || self.asides.iter().any(|other| of(&other.note));
        match rest {
            true => aside.unnamed(),
            false => aside.texts(),
        }
    }

    /// The stores that a start still looks into, if nothing is in its way.
    fn left_aside(&self) -> impl Iterator<Item = &Aside> {
        let taken = |by: &Note, aside: &Aside| {
            by.taken.contains(&aside.name) && !by.rest.contains_key(&aside.name)
        };
        self.asides.iter().filter(move |aside| {
            let others = self.asides.iter();
            let mut others = others.filter(|other| !other.marked && !taken(&self.note, other));
            !aside.marked && !taken(&self.note, aside) && !others.any(|it| taken(&it.note, aside))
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
            let read = match &self.read {
                Some((_, PendingDraftsLoad::Ready(drafts))) => &drafts[..],
                _ => &[],
            };
            let unmerged = &self.app.offline_drafts.unmerged_file;
            let files = self.file.iter().chain(&self.change);
            let files = files.flat_map(|file| &file.drafts).chain(read);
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
    /// it must not come back twice. (Another version of it may, beside it.)
    fn but_confirmed(&self, scope: &Scope, text: &str) -> String {
        let older = |whole: &str| words_of(whole).any(|word| self.in_file.contains(word));
        let confirmed = self.confirmed.get(scope);
        let Some((whole, _)) = confirmed.filter(|(it, _)| !it.is_empty() && !older(it)) else {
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
            for (scope, text) in self.still_to_come(aside) {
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

    fn tell_rooms(&mut self) {
        if !self.listed.is_empty() {
            let rooms = self.listed.iter().map(|id| listed(id)).collect();
            self.events.push_back(MatrixEvent::Rooms(rooms));
        }
    }

    /// Takes what the app told the worker. What is sent has been in view.
    fn drain(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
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
                self.changed.insert((room_id.clone(), thread.cloned()));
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
    fn work(&mut self) -> bool {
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
                tell,
            } => self.save((room_id, thread), text, below_stored, tell),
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

    fn save(&mut self, scope: Scope, text: String, below: bool, tell: bool) {
        let (room_id, thread) = scope.clone();
        let known = self.known.contains(&room_id.as_str());
        if known {
            let held = self.store.get(&scope).cloned().unwrap_or_default();
            let first = self.firsts.entry(scope.clone()).or_default();
            let text = if below {
                first.reads(held);
                below_stored(first.text.as_deref().unwrap_or_default(), &text)
            } else {
                *first = First {
                    told: true,
                    asked: first.asked,
                    ..First::default()
                };
                text
            };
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
            self.events
                .push_back(MatrixEvent::DraftNotSaved { room_id, thread });
        } else if tell {
            self.events
                .push_back(MatrixEvent::DraftSaved { room_id, thread });
        }
    }

    // ----- the shell ---------------------------------------------------------------

    /// The app hears `event`.
    fn hear(&mut self, event: MatrixEvent) {
        let mut sent = Vec::new();
        match &event {
            // (From here on the store is not the only one that has it.)
            MatrixEvent::Draft {
                room_id, thread, ..
            } => {
                self.confirmed.remove(&(room_id.clone(), thread.clone()));
            }
            MatrixEvent::LoggedIn { .. } => self.session = true,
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

    fn told(&mut self, event: MatrixEvent) {
        self.may_give_back(|app| app.on_matrix(event));
    }

    /// `what` may give messages back that nobody has confirmed. If the user's own is all there
    /// is of a text that was there twice, it is one they have seen.
    fn may_give_back(&mut self, what: impl FnOnce(&mut App)) {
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

    fn hear_next(&mut self) -> bool {
        let Some(event) = self.events.pop_front() else {
            return false;
        };
        self.hear(event);
        true
    }

    fn hear_of_a_draft(&mut self) -> bool {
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
    fn hear_a_draft(&mut self, event: MatrixEvent) {
        let begins = |event: &MatrixEvent| matches!(event, MatrixEvent::LoggedIn { .. });
        while self.waiting.is_some() && self.events.iter().any(begins) {
            self.hear_next();
        }
        self.hear(event);
    }

    /// A tick, for the stored drafts that wait for a pause in the typing.
    fn late_ones_come(&mut self) {
        self.may_give_back(App::hear_late_drafts);
        self.one_of_two(&[]);
        self.drain();
    }

    /// What the terminal's loop does each time around (`PendingDraftsIo::start_requested`).
    fn turn(&mut self) {
        self.notice(false);
        self.late_ones_come();
        if self.change.is_none() {
            self.change = self.app.take_pending_drafts_left();
        }
        if self.reading.is_none() && self.read.is_none() {
            self.reading = self.app.take_pending_drafts_load_user();
        }
    }

    fn write_file(&mut self, file: PendingDraftsFile) {
        self.file = (!file.drafts.is_empty()).then_some(file);
    }

    fn change_file(&mut self) {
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

    fn read_file(&mut self) {
        if let Some(user) = self.reading.take() {
            let load = self.load(&user);
            self.read = Some((user, load));
        }
    }

    /// What was read arrives (`apply_loaded_pending_drafts`).
    fn file_is_read(&mut self) {
        match self.read.take() {
            Some((user, PendingDraftsLoad::Ready(drafts))) => {
                self.file_comes(&drafts);
                self.app.clear_pending_drafts_file_locked();
                self.app.restore_and_flush_pending_drafts(&user, drafts);
                self.drain();
                self.file_is_beside_what_came_back();
            }
            Some((user, _)) => self.app.no_pending_drafts_file(&user),
            None => {}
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
    fn below_the_unknown(&mut self, firsts: &HashMap<Scope, First>) {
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

    /// Everything the app has of the conversation `scope`, each text by itself.
    fn texts_of(&self, scope: &Scope) -> Vec<String> {
        let mut texts = self.kept_of(scope);
        let handed = self.app.drafts.handed.values();
        let handed = handed.filter(|it| it.scope == *scope);
        texts.extend(handed.map(|it| it.text.clone()));
        texts
    }

    /// The same without the messages that are on their way.
    fn kept_of(&self, scope: &Scope) -> Vec<String> {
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
            if !(self.changed.contains(&scope) || aside || stashed || editing) {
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
    fn beside_what_came_back(&mut self, scope: &Scope, gone: &[String]) {
        let app = &self.app;
        let unheard = self.events.iter().any(|event| {
            matches!(event, MatrixEvent::DraftsCameBack { places, .. }
                if places.as_ref().is_none_or(|places| places.contains(scope)))
        });
        let untold = app.offline_drafts.is_new(scope) && !app.drafts.told.contains(scope);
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
    fn one_of_two(&mut self, words: &[String]) {
        for word in words {
            if self.may_double.contains(word) {
                let texts = self.texts_of(&self.words[word].0);
                if texts.iter().any(|text| words_of(text).any(|it| it == word)) {
                    self.may_return.insert(word.clone());
                }
            }
        }
    }

    /// The worker crashes, or begins anew.
    fn worker_goes(&mut self) {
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

    fn worker_is_back(&mut self) {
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
    fn must_log_in_again(&mut self, end: End) {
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
    fn nobody_hears_what_is_kept(&mut self) {
        for (scope, told) in std::mem::take(&mut self.confirmed) {
            let old = self.asides.last().map(|aside| &aside.store);
            let there = self.store.get(&scope);
            let there = there.or_else(|| old?.get(&scope)).cloned();
            self.is_kept_unsaid(&there.unwrap_or_default(), &told);
        }
    }

    /// The app is closed (`finish_drafts_and_worker_at_quit`), and started again.
    fn quit(&mut self, calm: bool) {
        if self.reading.is_some() && self.dice.one_in(2) {
            self.read_file();
        }
        if self.dice.one_in(2) {
            self.file_is_read();
        }
        self.change_file();
        // (Read while there was no worker: it is put where the drafts are now.)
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
        (self.app, self.commands) = new_app();
        self.up = true;
        self.restarting = false;
        self.session = false;
        self.queue.clear();
        self.events.clear();
        self.out.clear();
        self.change = None;
        self.reading = None;
        self.read = None;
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
            if super::holds(stored, &draft.text) {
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

    /// Nothing is left to be done, for now.
    fn settle(&mut self) {
        loop {
            self.turn();
            self.change_file();
            self.read_file();
            self.file_is_read();
            let told = self.on_the_way.pop();
            let quiet = told.is_none();
            told.into_iter().for_each(|event| self.hear_a_draft(event));
            if !self.work() && !self.hear_next() && quiet && self.change.is_none() {
                return;
            }
        }
    }

    // ----- the user ----------------------------------------------------------------

    fn key(&mut self, code: KeyCode, mods: KeyModifiers) {
        self.app
            .on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        self.drain();
    }

    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            if self.field {
                let mut text = self.app.composer.text().to_owned();
                let at = self.app.composer.cursor();
                text.insert(at, c);
                let cursor = at + c.len_utf8();
                self.app.on_event(InputEvent::Edit { text, cursor });
                self.drain();
            } else {
                self.key(KeyCode::Char(c), KeyModifiers::NONE);
            }
        }
    }

    fn perform(&mut self, action: Action) {
        self.app.perform(action);
        // (As after every click and key: `App::on_event`.)
        self.app.note_draft();
        self.drain();
    }

    /// What is in the composer is the user's from now on, also where the drafts file, which
    /// was not read yet, has something newer.
    fn see(&mut self) {
        let text = self.app.composer.text();
        if text.contains(OF_BOB) {
            self.fail("another account's draft is shown");
        }
        if let Some(word) = words_of(text).find(|word| !self.words.contains_key(*word)) {
            self.fail(&format!("{word} is there, and was never written"));
        }
        for word in words_of(self.app.composer.text()) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            self.in_view.insert(word.to_owned());
        }
    }

    fn editing(&self) -> bool {
        matches!(self.app.compose_mode, ComposeMode::Edit(_))
    }

    /// A word into the composer: one that is no draft if an edit or a command is there, unless
    /// it goes below the command.
    fn type_word(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        self.perform(Action::Focus(Pane::Composer));
        let before = self.app.composer.text().to_owned();
        let text = before.as_str();
        let below = !text.is_empty() && self.dice.one_in(4) && !self.editing();
        let elsewhere = self.editing() || is_slash_command(text) && !below;
        let n = self.words.len();
        let word = format!("{}{n}", if elsewhere { 'c' } else { 'w' });
        if below {
            self.perform(Action::Newline);
            self.perform(Action::Newline);
        } else if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            self.type_text(" ");
        }
        self.type_text(&word);
        if self.dice.one_in(3) {
            self.type_text(" ");
        }
        self.written(&scope, &before, &[word]);
    }

    /// Two paragraphs from the clipboard, or one.
    fn paste(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        self.perform(Action::Focus(Pane::Composer));
        let before = self.app.composer.text().to_owned();
        let n = self.words.len();
        let below = self.dice.one_in(2);
        let between = if below { "\n\n" } else { " " };
        let elsewhere = self.editing() || is_slash_command(&before) && !below;
        let kind = if elsewhere { 'c' } else { 'w' };
        let words = [format!("{kind}{n}"), format!("{kind}{}", n + 1)];
        if !before.is_empty() && !before.ends_with(char::is_whitespace) {
            self.type_text(" ");
        }
        self.app.on_event(InputEvent::Paste(words.join(between)));
        self.drain();
        self.written(&scope, &before, &words);
    }

    /// `words` were written into the composer, where `before` was.
    fn written(&mut self, scope: &Scope, before: &str, words: &[String]) {
        for word in words {
            // (Where the app has just moved the keys, nothing is typed.)
            let mut there = self.app.composer.text().split_whitespace();
            let there = there.any(|there| there == word);
            self.steps.push(format!("  {word} there: {there}"));
            if there && word.starts_with('w') {
                self.in_view.insert(word.clone());
                self.words
                    .insert(word.clone(), (scope.clone(), Fate::Written));
            }
        }
        if self.app.composer.text() != before {
            self.see();
            self.beside_what_came_back(scope, &[]);
        }
        self.part_of_a_command();
    }

    /// What is in the composer is no draft if it is a command now.
    fn part_of_a_command(&mut self) {
        if !self.editing() && is_slash_command(self.app.composer.text()) {
            for word in words_of(self.app.composer.text()) {
                self.words.get_mut(word).expect("a word").1 = Fate::Open;
            }
        }
    }

    /// The last word is taken away again, or a command from its beginning: so much of it, or
    /// it all, that it is none any more.
    fn take_back(&mut self) {
        if self.app.attach_scope().is_none() {
            return;
        }
        self.perform(Action::Focus(Pane::Composer));
        let text = self.app.composer.text().to_owned();
        // (What came by itself in this moment is not meant.)
        if !words_of(&text).all(|word| self.in_view.contains(word)) {
            return;
        }
        let command = !self.editing() && starts_with_slash(&text);
        let gone = if command && self.dice.one_in(2) {
            for _ in text.chars() {
                self.key(KeyCode::Left, KeyModifiers::NONE);
            }
            let front = text.split("\n\n").next().unwrap_or_default();
            let front = match self.dice.below(3) {
                0 => 1,
                1 => front.len(),
                _ => (front.len() + 2).min(text.len()),
            };
            for _ in 0..front {
                self.key(KeyCode::Delete, KeyModifiers::NONE);
            }
            for _ in text.chars() {
                self.key(KeyCode::Right, KeyModifiers::NONE);
            }
            text[..front].to_owned()
        } else {
            let left = text.trim_end();
            let left = left.rfind(char::is_whitespace).map_or(0, |at| at + 1);
            // Maybe with the line breaks before it.
            let left = match self.dice.one_in(2) {
                true => text[..left].trim_end().len(),
                false => left,
            };
            for _ in text.chars() {
                self.key(KeyCode::Right, KeyModifiers::NONE);
            }
            for _ in left..text.len() {
                self.key(KeyCode::Backspace, KeyModifiers::NONE);
            }
            text[left..].to_owned()
        };
        self.steps.push(format!("  {gone:?} is taken away"));
        let there: HashSet<&str> = words_of(self.app.composer.text()).collect();
        let gone = words_of(&gone).filter(|word| !there.contains(word));
        let gone: Vec<String> = gone.map(str::to_owned).collect();
        self.given_up(&gone, Fate::Deleted);
        self.part_of_a_command();
    }

    /// The words in the composer, or waiting there for a command, that `what` takes away.
    /// (None if it goes to another conversation, as Enter does in the list of rooms: what was
    /// in this one waits there.)
    fn taken_by(&mut self, what: impl FnOnce(&mut Self)) -> Vec<String> {
        let there = |app: &App| {
            let waits = app.attach_scope().map_or_else(String::new, |scope| {
                let aside = app.drafts.aside.get(&scope);
                let aside = aside.map_or("", |aside| aside.text.as_str());
                super::above(aside, app.attach.stashed(&scope))
            });
            super::above(&waits, app.composer.text())
        };
        let place = self.app.attach_scope();
        let before = there(&self.app);
        what(self);
        if self.app.attach_scope() != place {
            return Vec::new();
        }
        let after = there(&self.app);
        let after: HashSet<&str> = words_of(&after).collect();
        words_of(&before)
            .filter(|word| !after.contains(word))
            .map(str::to_owned)
            .collect()
    }

    fn enter(&mut self) {
        // (Also one with a text below it, or a stored draft above that has just come.)
        let text = self.app.composer.text();
        let above = self.app.unseen_draft_in_composer().unwrap_or_default();
        let command = starts_with_slash(text) || starts_with_slash(&text[above.len()..]);
        let command = command && !self.editing();
        let taken = self.taken_by(|world| world.key(KeyCode::Enter, KeyModifiers::NONE));
        self.app.modal = None;
        if command {
            self.given_up(&taken, Fate::Open);
            self.part_of_a_command();
        }
    }

    fn ctrl_c(&mut self) {
        let control = KeyModifiers::CONTROL;
        let edit = self.editing();
        let taken = self.taken_by(|world| world.key(KeyCode::Char('c'), control));
        if !edit {
            self.given_up(&taken, Fate::Deleted);
        }
    }

    fn given_up(&mut self, words: &[String], fate: Fate) {
        for word in words {
            if !self.in_view.contains(word) {
                self.fail(&format!("{word} was deleted and never in view"));
            }
            self.words.get_mut(word).expect("a word").1 = fate;
        }
        if let Some(scope) = self.app.attach_scope() {
            self.beside_what_came_back(&scope, words);
        }
        self.one_of_two(words);
    }

    /// The open conversation has messages, one of them the user's.
    fn messages(&mut self) -> bool {
        if self.app.thread_open() {
            return false;
        }
        let Some(open) = self.app.open_index() else {
            return false;
        };
        let message = |n: usize, own: bool| Message {
            id: n.to_string(),
            item: Some(ItemRef::Event(format!("$e{n}"))),
            sender: if own { "me" } else { "ann" }.to_owned(),
            body: format!("line {n}"),
            own,
            ..Message::default()
        };
        self.app.rooms[open].messages = vec![message(0, false), message(1, true)];
        true
    }

    fn open(&mut self, scope: &Scope) -> bool {
        let Some(at) = self.app.rooms.iter().position(|room| room.id == scope.0) else {
            return false;
        };
        self.perform(Action::OpenRoom(at));
        if scope.1.is_some() && self.messages() {
            self.app.open_thread(0);
        }
        self.app.note_draft();
        self.drain();
        self.see();
        self.app.attach_scope().as_ref() == Some(scope)
    }

    /// The user writes and sends what they have written there once before, and have not seen
    /// yet: it is the stored draft, or in the drafts file.
    fn send_again(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let file = file.filter(|it| (&it.room_id, &it.thread) == (&scope.0, &scope.1));
        let there = self.store.get(&scope).into_iter();
        let there = there.chain(file.map(|it| &it.text));
        let word = there
            .map(|text| text.trim())
            .find(|text| self.words.contains_key(*text) && !self.in_view.contains(*text));
        let normal = self.app.compose_mode == ComposeMode::Normal;
        let Some(word) = word.map(str::to_owned) else {
            return;
        };
        let empty = self.app.composer.text().is_empty() && self.app.draft_text(&scope).is_empty();
        if !normal || !empty || self.twice.contains(&word) {
            return;
        }
        self.perform(Action::Focus(Pane::Composer));
        self.type_text(&word);
        if self.app.composer.text() != word {
            return;
        }
        self.steps.push(format!("  {word}"));
        self.words.get_mut(&word).expect("a word").1 = Fate::Open;
        self.may_double.insert(word.clone());
        self.may_return.insert(word.clone());
        self.in_view.insert(word.clone());
        self.twice.insert(word.clone());
        self.key(KeyCode::Enter, KeyModifiers::NONE);
        if self.app.composer.text() != word {
            // It went. What is there as well has still not been seen.
            self.in_view.remove(&word);
        }
    }

    /// The user writes, and does not send, what waits there and they have not seen yet, or the
    /// last of it: they had written it before the session ended, and miss it.
    fn write_again(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        let there = self.store.get(&scope).cloned().unwrap_or_default();
        let unseen = |word: &str| !self.in_view.contains(word) && !self.twice.contains(word);
        let normal = self.app.compose_mode == ComposeMode::Normal;
        let empty = self.app.composer.text().is_empty() && self.app.draft_text(&scope).is_empty();
        if !normal || !empty || there.is_empty() || !words_of(&there).all(unseen) {
            return;
        }
        let last = there.rsplit("\n\n").next().unwrap_or_default().to_owned();
        let text = if self.waiting_rolls(2) { there } else { last };
        self.perform(Action::Focus(Pane::Composer));
        self.app.on_event(InputEvent::Paste(text.clone()));
        self.drain();
        self.steps.push(format!("  {text:?}"));
        if !self.app.composer.text().contains(&text) {
            return;
        }
        for word in words_of(&text) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            for words in [
                &mut self.may_double,
                &mut self.may_return,
                &mut self.in_view,
                &mut self.twice,
            ] {
                words.insert(word.to_owned());
            }
        }
        if self.waiting_rolls(2) {
            self.app.save_idle_draft(Duration::ZERO);
            self.drain();
        }
    }

    /// The chat with somebody is there already: it opens with what was begun.
    fn begin_a_chat(&mut self) {
        let at = self.dice.below(ROOMS.len());
        let scope = (ROOMS[at].to_owned(), None);
        if !self.app.worker_live() || !self.app.rooms.iter().any(|room| room.id == scope.0) {
            return;
        }
        let direct = crate::manage::Click::Stage(crate::manage::Stage::Direct);
        self.perform(Action::Manage(direct));
        self.type_text("@ann:x");
        self.key(KeyCode::Enter, KeyModifiers::NONE);
        let word = format!("w{}", self.words.len());
        self.type_text(&word);
        // (Where the app has just moved the keys, nothing is typed.)
        if !matches!(&self.app.modal, Some(Modal::New(popup)) if popup.message == word) {
            self.app.modal = None;
            return;
        }
        self.words
            .insert(word.clone(), (scope.clone(), Fate::Written));
        self.app.on_matrix(MatrixEvent::Manage(ManageEvent::Opened {
            request: self.app.manage.requests_for_test(),
            result: Ok(scope.0),
        }));
        self.drain();
        self.app.modal = None;
        self.steps.push(format!("  {word} in {}", ROOMS[at]));
        self.in_view.insert(word);
        self.beside_what_came_back(&(ROOMS[at].to_owned(), None), &[]);
        // An Enter within a second is still for the window.
        self.app.time_passes(Duration::from_secs(1));
    }

    fn scopes() -> [Scope; 3] {
        [
            (ROOMS[0].to_owned(), None),
            (ROOMS[1].to_owned(), None),
            (ROOMS[0].to_owned(), Some(ROOT.to_owned())),
        ]
    }

    /// Time goes by: the user sees what is there, and what is written is stored.
    fn time_passes(&mut self) {
        self.app.after_a_pause();
        // (What waited for that comes, and the user looks at it.)
        self.late_ones_come();
        self.app.after_a_pause();
        self.see();
        if self.dice.one_in(3) {
            // So long that the worker is done with all it was told.
            while self.work() | self.hear_next() {}
            for at in self.app.drafts.sent_by_us.values_mut() {
                *at = at.checked_sub(Duration::from_secs(11)).unwrap_or(*at);
            }
        }
        self.app.save_idle_draft(Duration::ZERO);
        self.drain();
    }

    fn user(&mut self) {
        let empty = self.app.composer.text().is_empty();
        let step = match empty && self.commands_often && self.dice.one_in(3) {
            _ if self.waiting_rolls(6) => 30,
            true => 15,
            false => self.dice.below(30),
        };
        let said = match step {
            0..6 => "type a word",
            6..9 => "look",
            9..11 => "Enter",
            11..14 => "open a conversation",
            14 => "edit",
            15 | 16 => "command",
            17 => "Ctrl-C",
            18 => "Esc",
            19 => "reply",
            20 => "a message begun in the New chat window",
            21 | 22 => "Alt-A",
            23 | 24 => "paste",
            25 | 26 => "take the last word back, or the command",
            27 | 28 => "send what is there already",
            30 => "write what waits there",
            _ => "stored after a second",
        };
        self.steps.push(said.to_owned());
        let place = self.app.attach_scope();
        let before = self.drafts();
        match step {
            0..6 => self.type_word(),
            6..9 => self.time_passes(),
            9..11 => self.enter(),
            11..14 => {
                let at = self.dice.below(3);
                let scope = &Self::scopes()[at];
                let there = self.open(scope);
                self.steps.push(format!("  {scope:?} there: {there}"));
            }
            14 => {
                if self.messages() {
                    self.app.timeline.selected = Some(1);
                    self.perform(Action::Edit);
                }
            }
            15 | 16 => {
                let text = self.app.composer.text();
                if self.app.attach_scope().is_some() && !self.editing() && !is_slash_command(text) {
                    // (The last one may also be what became of another command.)
                    let command = ["/poll ", "/me ", "/upload "][self.dice.below(3)];
                    self.app.stash_draft_for_command(command);
                    self.type_word();
                }
            }
            17 => self.ctrl_c(),
            18 => {
                let command = is_slash_command(self.app.composer.text()) && !self.editing();
                let taken = self.taken_by(|world| world.key(KeyCode::Esc, KeyModifiers::NONE));
                if command && self.app.attach_scope().is_some() {
                    self.given_up(&taken, Fate::Open);
                }
            }
            19 => {
                if self.messages() {
                    self.app.timeline.selected = Some(0);
                    self.perform(Action::Reply);
                }
            }
            20 => self.begin_a_chat(),
            21 | 22 => {
                let edit = self.editing();
                self.perform(Action::Attach);
                if !edit && self.app.attach_scope().is_some() && self.dice.one_in(2) {
                    self.type_word();
                }
            }
            23 | 24 => self.paste(),
            25 | 26 => self.take_back(),
            27 | 28 => self.send_again(),
            30 => self.write_again(),
            _ => {
                self.app.save_idle_draft(Duration::ZERO);
                self.drain();
            }
        }
        // (Looking and going elsewhere change nothing, but let in what comes by itself.)
        if !(6..9).contains(&step) && !(11..14).contains(&step) {
            self.changed_since(before);
        }
        let now = self.app.attach_scope();
        if now != place {
            if let Some(now) = &now
                && self.app.composer.text().trim().is_empty()
                && !self.app.draft_text(now).is_empty()
            {
                self.fail("a draft is hidden behind an empty message box");
            }
            if step != 20 {
                // The user went there. (The chat opens by itself: what is in it is new to them.)
                self.see();
            }
        }
    }

    /// The user has changed the drafts, which were `before`.
    fn changed_since(&mut self, before: [Option<String>; 3]) {
        let after = self.drafts();
        let changed = before.into_iter().zip(after).zip(Self::scopes());
        let changed = changed.filter(|((before, after), _)| before != after);
        self.changed.extend(changed.map(|(_, scope)| scope));
    }

    /// The session ends, and the app is closed at the login screen: mostly before it has heard
    /// what became of the last drafts, and before it has read the drafts file, which may have a
    /// text of its own beside each of them.
    fn end_and_quit(&mut self) {
        if self.up && self.waiting_rolls(2) {
            self.write_what_only_the_file_has();
        }
        let end = match self.waiting_rolls(2) {
            true => End::ForGood,
            false => End::Password,
        };
        self.steps.push("the session ends, and quit".to_owned());
        self.must_log_in_again(end);
        if self.waiting_rolls(4) {
            while self.hear_next() {}
        }
        self.tell_all();
        self.quit(false);
    }

    /// The worker was gone as the app was closed, so what was written last is in the drafts file
    /// alone. At the next start the store tells its draft, and that file is not read yet.
    fn write_what_only_the_file_has(&mut self) {
        self.steps.push("only the file has it".to_owned());
        self.quit(false);
        while self.hear_next() {}
        let at = self.dice.below(3);
        if !self.open(&Self::scopes()[at]) {
            return;
        }
        self.see();
        self.worker_goes();
        let before = self.drafts();
        self.type_word();
        self.changed_since(before);
        self.quit(false);
        while self.hear_next() {}
        if self.open(&Self::scopes()[at]) {
            while self.work() | self.hear_next() | self.hear_of_a_draft() {}
            self.see();
        }
    }

    /// The session ends for good, and the user logs in again. They miss what waited, and write
    /// it once more before the store has told it; or they see it there. Then they may send it,
    /// so that it waits once more should this session end as well, or take it away, which the
    /// store does not hear of then.
    fn miss_what_waited(&mut self) {
        self.steps
            .push("log in again, and miss what waited".to_owned());
        self.must_log_in_again(End::ForGood);
        self.log_in(false);
        while self.hear_next() {}
        let at = self.dice.below(3);
        if !self.open(&Self::scopes()[at]) {
            return;
        }
        let before = self.drafts();
        if self.waiting_rolls(2) {
            self.write_again();
            self.changed_since(before);
        }
        while self.work() | self.hear_next() | self.hear_of_a_draft() {}
        self.see();
        let before = self.drafts();
        if self.waiting_rolls(2) {
            self.steps.push("Enter".to_owned());
            self.enter();
            self.changed_since(before);
        } else if self.waiting_rolls(2) {
            self.steps.push("Ctrl-C, a while later".to_owned());
            self.app.after_a_pause();
            // (A key that changes nothing: from here on the draft was seen.)
            self.key(KeyCode::Left, KeyModifiers::NONE);
            self.see();
            self.ctrl_c();
            self.changed_since(before);
        }
    }

    /// The drafts of all conversations, as they would be stored.
    fn drafts(&self) -> [Option<String>; 3] {
        let open = self.app.attach_scope();
        Self::scopes().map(|scope| match open.as_ref() == Some(&scope) {
            true => Some(self.app.draft_text(&scope)),
            false => self.app.waiting_draft(&scope),
        })
    }

    // ----- the rest ----------------------------------------------------------------

    fn step(&mut self) {
        // While the login form is open the keys are its own.
        if self.session && self.misses && self.waiting_rolls(6) {
            match self.waiting_rolls(4) {
                true => self.end_and_quit(),
                false => self.miss_what_waited(),
            }
        } else if self.session && self.dice.one_in(2) {
            self.user();
        } else {
            let file_first = self.from_both && (self.reading.is_some() || self.read.is_some());
            let step = match self.dice.below(42) {
                step @ 24..28 if file_first => step + 4,
                step => step,
            };
            let said = match step {
                0..12 => "the worker works",
                12..24 => "the app hears",
                24..28 => "a stored draft arrives",
                28..30 => "the file is read",
                30..32 => "what was read arrives",
                32 => "the file is changed",
                33 => "a room is listed",
                34 => "the store is full, or not any more",
                35 => "the worker crashes, or begins anew",
                36 | 37 => "the worker is back, or the user logged in again",
                38 => "log in again",
                39 => "log in again, on a new device",
                40 => "the store cannot be opened, and then can",
                _ => "quit and start",
            };
            self.steps.push(said.to_owned());
            match step {
                0..12 => {
                    for _ in 0..=self.dice.below(3) {
                        self.work();
                    }
                }
                12..24 => {
                    for _ in 0..=self.dice.below(3) {
                        self.hear_next();
                    }
                }
                24..28 => {
                    self.hear_of_a_draft();
                }
                28..32 if self.misses && !self.waiting_rolls(6) => {}
                28..30 => self.read_file(),
                30..32 => self.file_is_read(),
                32 => self.change_file(),
                33 => {
                    if self.up && self.session && self.listed.len() < ROOMS.len() {
                        for room in ROOMS {
                            if !self.listed.contains(&room) {
                                self.listed.push(room);
                            }
                            if !self.known.contains(&room) {
                                self.known.push(room);
                            }
                        }
                        self.tell_rooms();
                    }
                }
                34 => self.full = !self.full && self.dice.one_in(2),
                35 => {
                    if self.up {
                        self.worker_goes();
                    }
                }
                36 | 37 => {
                    if !self.up {
                        self.worker_is_back();
                    } else if !self.session && self.events.is_empty() {
                        self.log_in(false);
                    }
                }
                38..41 => {
                    if self.session {
                        let ends = [End::Password, End::ForGood, End::Blocked];
                        self.must_log_in_again(ends[step - 38]);
                    }
                }
                _ => self.quit(false),
            }
        }
        self.turn();
        if self.quick && !self.dice.one_in(4) {
            while self.work() | self.hear_next() | self.hear_of_a_draft() {}
            self.steps.push("  (all of it done)".to_owned());
        }
        self.tell_all();
        self.nothing_is_lost();
        self.unseen_is_known();
        self.stored_is_stored();
    }

    /// Where the app says that all is stored, a start from nothing but the store and the file
    /// has every word that was neither sent nor deleted. (Unless the store has refused one,
    /// and the app has not heard of that yet.)
    fn stored_is_stored(&self) {
        let refused = |event: &MatrixEvent| matches!(event, MatrixEvent::DraftNotSaved { .. });
        if !self.app.drafts_stored() || self.events.iter().any(refused) {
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

    /// What waits for a command, and was never in view, is known to be unseen: else it would
    /// go with the command, or be sent with what that is made into.
    fn unseen_is_known(&mut self) {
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

    fn tell_all(&mut self) {
        if self.tell {
            self.steps.push(self.what_there_is());
        }
    }

    fn what_there_is(&self) -> String {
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
    fn nothing_is_lost(&mut self) {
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
        places.extend(self.store.values().cloned());
        places.extend(self.queue.iter().filter_map(saved).map(str::to_owned));
        let aside = self.left_aside();
        let aside = aside.flat_map(|aside| self.still_to_come(aside));
        places.extend(aside.map(|(_, text)| text));
        let there: HashSet<&str> = places.iter().flat_map(|text| words_of(text)).collect();
        let lost = self
            .words
            .iter()
            .find(|(word, (_, fate))| *fate == Fate::Written && !there.contains(word.as_str()))
            .map(|(word, _)| word.clone());
        if let Some(word) = lost {
            self.fail(&format!("{word} is nowhere"));
        }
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
                text = super::above(&aside.text, &text);
            }
            text = super::above(self.app.attach.stashed(&scope), &text);
            found.push((scope, text));
        }
        found
    }

    /// Each word is in the draft of its own conversation, once.
    fn all_is_there(&mut self) {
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
        // (A command that is written beside a draft is not kept.)
        let again = self.found_at_a_calm_start();
        let words = |found: &[(Scope, String)]| -> Vec<Vec<String>> {
            let written = |word: &&str| self.words[*word].1 == Fate::Written;
            let each = found.iter().map(|(_, text)| words_of(text).filter(written));
            each.map(|words| words.map(str::to_owned).collect())
                .collect()
        };
        if words(&again) != words(&found) {
            self.steps.push(format!("then: {}", listing(&again)));
            self.fail("another text at the next start");
        }
    }

    fn fail(&self, what: &str) -> ! {
        let why = format!("{what}\nafter:\n{}", self.steps.join("\n"));
        // (Nothing is printed for each: the shortest is told in the end.)
        std::panic::resume_unwind(Box::new(why));
    }
}

/// Goes through an order of up to 60 steps for each number. `field`: typed in the browser.
/// (Nothing else is another then: each number stands for the same order as ever.) With another one
/// of `ends` each number is another order.
fn go_through(seeds: impl ExactSizeIterator<Item = u64>, field: bool, ends: Ends) {
    let orders = seeds.len();
    let begun = Instant::now();
    // The shortest of each kind of failure (what, and after which step), and how many.
    let mut failed: BTreeMap<String, (usize, u64, String)> = BTreeMap::new();
    let go = |seed: u64, tell: bool| {
        std::panic::catch_unwind(|| {
            let mut world = World::new(seed, tell, field, ends);
            for _ in 0..10 + world.dice.below(50) {
                world.step();
            }
            world.all_is_there();
        })
    };
    for seed in seeds {
        let order = go(seed, false);
        if let Err(why) = order {
            let why = why.downcast::<String>().map(|why| *why).unwrap_or_default();
            let kind = |line: Option<&str>| {
                let line = line.unwrap_or("a panic").trim();
                line.replace(|c: char| c.is_ascii_digit(), "")
            };
            // (The last step says something only if it failed there.)
            let last = why.lines().last().filter(|_| !why.contains("found: "));
            let kind = format!("{}, {}", kind(why.lines().next()), kind(last.or(Some(""))));
            let (times, shortest, said) = failed.entry(kind).or_insert((0, seed, why.clone()));
            *times += 1;
            if why.lines().count() < said.lines().count() {
                (*shortest, *said) = (seed, why);
            }
        }
    }
    if failed.is_empty() {
        println!("{orders} orders in {:?}", begun.elapsed());
        return;
    }
    let mut kinds: Vec<_> = failed.into_iter().collect();
    kinds.sort_by_key(|(_, (_, _, said))| said.lines().count());
    let times: usize = kinds.iter().map(|(_, (times, _, _))| times).sum();
    let mut told = format!("{times} of {orders} orders in {:?}\n", begun.elapsed());
    for (kind, (times, seed, _)) in &kinds {
        told.push_str(&format!("{times} times, the shortest is {seed}: {kind}\n"));
    }
    for (_, (_, seed, _)) in kinds.iter().take(12) {
        // Once more, with all there was.
        let said = go(*seed, true).err();
        let said = said.and_then(|why| why.downcast::<String>().ok());
        told.push_str(&format!("\n{seed}: {}\n", said.unwrap_or_default()));
    }
    panic!("{told}");
}

/// So many orders are gone through at every run of the tests, in a fraction of a second. After
/// a change to how drafts are kept it is worth a few minutes to go through 100,000 of other
/// numbers once.
const ORDERS: u32 = 200;

/// Whatever comes first, no word of a draft is lost, doubled, or sent unseen.
#[test]
fn a_draft_survives_whatever_order_things_happen_in() {
    for field in [false, true] {
        go_through((0..ORDERS).map(u64::from), field, Ends::WithNothing);
    }
}

/// Nor is what waited to be sent as a session ended for good, which is a draft in the store of
/// a later one before the app hears of that: whatever fails of what brings it there, and also
/// should that session end for good as well.
#[test]
fn what_waited_at_the_end_of_a_session_survives_whatever_order_things_happen_in() {
    for field in [false, true] {
        go_through((0..ORDERS).map(u64::from), field, Ends::WhatWaits);
    }
}

/// Nor are the drafts of a session whose password was asked for again, and gave a new device: its
/// store is new, and the app hears of that only by what came back there.
#[test]
fn a_draft_survives_a_password_that_gives_a_new_device() {
    for field in [false, true] {
        go_through((0..ORDERS).map(u64::from), field, Ends::OnNewDevices);
    }
}

/// Orders that lost a word, doubled one or sent it unseen, at one time or another. (A change of
/// what is done here makes other orders of the same numbers.)
const FAILED_ONCE: [u64; 113] = [
    77, 109, 200, 206, 346, 376, 406, 530, 649, 901, 1_060, 1_835, 2_559, 2_951, 3_226, 3_258,
    3_391, 3_624, 4_007, 4_185, 4_925, 4_942, 5_095, 5_099, 5_140, 5_485, 5_584, 5_669, 6_360,
    6_375, 8_735, 10_102, 10_385, 10_443, 10_462, 10_871, 11_899, 12_052, 12_412, 12_685, 14_391,
    14_767, 17_060, 17_718, 19_729, 20_379, 20_591, 22_214, 22_639, 23_095, 23_223, 25_488, 25_628,
    25_960, 26_190, 27_062, 28_239, 28_825, 29_489, 33_566, 36_823, 38_925, 44_690, 55_594, 75_699,
    76_388, 91_809, 97_162, 105_938, 107_921, 109_227, 118_362, 119_674, 129_812, 149_328, 154_876,
    203_447, 232_329, 265_024, 271_673, 291_336, 2_048_389, 2_053_775, 2_071_950, 2_093_948,
    10_017_655, 10_036_072, 10_037_850, 10_042_466, 10_045_085, 10_047_505, 20_005_206, 20_021_819,
    20_030_259, 20_083_117, 700050601, 1100061764, 1400009310, 6_762, 15_430, 17_401, 19_337,
    23_401, 31_133, 38_821, 51_331, 19_919, 94_440, 82_778, 95_854, 77_543, 66_030, 16_877,
];

#[test]
fn a_draft_survives_the_orders_that_lost_one_before() {
    for ends in [Ends::WithNothing, Ends::WhatWaits, Ends::OnNewDevices] {
        for field in [false, true] {
            go_through(FAILED_ONCE.into_iter(), field, ends);
        }
    }
}
