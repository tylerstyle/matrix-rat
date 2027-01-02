//! What happens to drafts in orders nobody thought of: the user, the worker, its store, the
//! drafts file and the end of a session take turns by the dice. Every word that is written is
//! one of its own, so that it can be told what became of it.
//!
//! What is not in it: a logout, a room that is left (its drafts go with it), files that are
//! attached, a drafts file of a later version, and what a page of the browser leaves to the next
//! one. Another account writes one draft, and is seen to have nothing of all this.
//!
//! | File | Holds |
//! |---|---|
//! | `user.rs` | what the user does |
//! | `worker.rs` | what the worker does, and what the app hears of it |
//! | `session.rs` | sessions that begin and end |
//! | `aside.rs` | the stores of sessions that ended |
//! | `file.rs` | the drafts file |
//! | `holds.rs` | what must be true after each step |
//!
//! In here is the world they all act on ([`World`]), the step by the dice, and the tests.

mod aside;
mod file;
mod holds;
mod session;
mod user;
mod worker;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use aside::Aside;
use tokio::sync::mpsc::UnboundedReceiver;
use worker::First;

use super::late::ME;
use super::offline::OfflineDraft;
use super::{App, PendingDraftsFile, Scope};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::waited::Note;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};

const ROOMS: [&str; 2] = ["!a:x", "!b:x"];
const ROOT: &str = "$e0";
/// What another account writes.
const OF_BOB: &str = "of another account";

/// Numbers that are the same at every run (splitmix64).
pub(super) struct Dice(pub(super) u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.roll() % n as u64).expect("it is below n")
    }

    pub(super) fn one_in(&mut self, n: usize) -> bool {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ends {
    /// Nothing waits in it, and what it has is gone with it.
    WithNothing,
    /// See [`World::waiting`].
    WhatWaits,
    /// So it is, and see [`World::devices`].
    OnNewDevices,
    /// So it is, and see [`World::cuts`].
    CutShort,
    /// As on new devices, and see [`World::slow`].
    WithASlowFolder,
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
    /// The program may be killed at any step, also in the middle of the start of a session, or
    /// another page takes that over. Reads of the store fail, and old stores are gone. With dice
    /// of their own, too.
    cuts: Option<Dice>,
    /// The folder of the drafts file may not answer in time: as somebody logs in, and there at the
    /// next login or as the app closes, or not even then. With dice of their own, too.
    slow: Option<Dice>,
    /// The user misses what waited, and sessions end for good more often.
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
    /// What the store holds is in the drafts file as well, and the store takes nothing at first.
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

    /// `pending-drafts.json`, and what it is being changed to.
    file: Option<PendingDraftsFile>,
    change: Option<PendingDraftsFile>,

    words: BTreeMap<String, (Scope, Fate)>,
    /// The words the user has seen since the app was started: typed, opened, or in the
    /// composer for a while.
    in_view: HashSet<String>,
    /// The conversations whose draft the user has changed since the app was started, with what it was
    /// before: who types something and takes it back has changed nothing. (None: they have, whatever
    /// there is now. They have sent something, or changed a draft that the store had told.)
    changed: HashMap<Scope, Option<String>>,
    /// Words that may be there twice: the user has changed a draft for which the drafts file
    /// has a text with them as well, or they are in the store below a draft that the app was
    /// not told before the worker went, so that it cannot know they are.
    may_double: HashSet<String>,
    /// The app has kept these though the store had them, for nobody had said so.
    unsaid: HashSet<String>,
    /// Starts have put them into the store from older ones.
    brought: HashSet<String>,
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
            devices: (!matches!(ends, Ends::WithNothing | Ends::WhatWaits))
                .then_some(Dice(seed.rotate_left(32))),
            slow: (ends == Ends::WithASlowFolder).then_some(Dice(seed.rotate_left(48))),
            cuts: (ends == Ends::CutShort).then_some(Dice(!seed.rotate_left(16))),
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
            words: BTreeMap::new(),
            in_view: HashSet::new(),
            changed: HashMap::new(),
            may_double: HashSet::new(),
            unsaid: HashSet::new(),
            brought: HashSet::new(),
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

    /// A new word that is written in `scope`.
    fn word(&mut self, scope: &Scope) -> String {
        let word = format!("w{}", self.words.len());
        self.words
            .insert(word.clone(), (scope.clone(), Fate::Written));
        word
    }

    // ----- the worker --------------------------------------------------------------

    // ----- the shell ---------------------------------------------------------------

    /// Nothing is left to be done, for now.
    fn settle(&mut self) {
        loop {
            self.turn();
            self.change_file();
            let told = self.on_the_way.pop();
            let quiet = told.is_none();
            told.into_iter().for_each(|event| self.hear_a_draft(event));
            if !self.work() && !self.hear_next() && quiet && self.change.is_none() {
                return;
            }
        }
    }

    // ----- the user ----------------------------------------------------------------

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

    /// The user has changed the drafts, which were `before`.
    fn changed_since(&mut self, before: [Option<String>; 3]) {
        let after = self.drafts().map(Option::unwrap_or_default);
        let before = before.map(Option::unwrap_or_default);
        let changed = before.into_iter().zip(after).zip(Self::scopes());
        for ((before, after), scope) in changed.filter(|((before, after), _)| before != after) {
            let was = self.changed.entry(scope.clone()).or_insert(Some(before));
            if self.app.drafts.told.contains(&scope) {
                *was = None;
            } else if *was == Some(after) {
                self.changed.remove(&scope);
            }
        }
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

    fn goes_through(&mut self) {
        for _ in 0..10 + self.dice.below(50) {
            self.step();
        }
        self.all_is_there();
    }

    /// What is there in the end, and how the dice lie.
    fn how_it_ends(&self) -> String {
        let store: BTreeMap<_, _> = self.store.iter().collect();
        let fates: BTreeMap<_, _> = self.words.iter().collect();
        let others = [&self.waiting, &self.devices, &self.cuts, &self.slow];
        let others = others.map(|dice| dice.as_ref().map(|dice| dice.0));
        format!("{} {others:?} {store:?} {fates:?}", self.dice.0)
    }

    fn step(&mut self) {
        if self.cut_rolls(24) {
            self.steps.push("killed".to_owned());
            self.is_killed();
        // While the login form is open the keys are its own.
        } else if self.session && self.misses && self.waiting_rolls(6) {
            match self.waiting_rolls(4) {
                true => self.end_and_quit(),
                false => self.miss_what_waited(),
            }
        } else if self.session && self.dice.one_in(2) {
            self.user();
        } else {
            let step = self.dice.below(42);
            let said = match step {
                0..12 => "the worker works",
                12..24 => "the app hears",
                24..28 => "a stored draft arrives",
                28..32 => "the file is read, if somebody logs in",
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
                28..32 => self.the_file_comes_first(),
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
        self.who_is_asked_answers();
    }

    fn tell_all(&mut self) {
        if self.tell {
            self.steps.push(self.what_there_is());
        }
    }

    fn fail(&self, what: &str) -> ! {
        let why = format!("{what}\nafter:\n{}", self.steps.join("\n"));
        // (Nothing is printed for each: the shortest is told in the end.)
        std::panic::resume_unwind(Box::new(why));
    }
}

/// Goes through an order of up to 60 steps for each number, typed in the terminal and in the
/// browser. (Nothing else is another then: each number stands for the same order as ever.) With
/// each of `ends` a number is another order.
fn go_through(seeds: impl ExactSizeIterator<Item = u64> + Clone, ends: &[Ends]) {
    let ways = ends.iter().flat_map(|ends| [(ends, false), (ends, true)]);
    // (What fails in one of them says nothing of the others.)
    let told = ways.filter_map(|(ends, field)| {
        let what = what_fails(seeds.clone(), field, *ends)?;
        let typed = if field { "browser" } else { "terminal" };
        Some(format!("{ends:?}, typed in the {typed}: {what}"))
    });
    let told: Vec<String> = told.collect();
    assert!(told.is_empty(), "{}", told.join("\n"));
}

/// What fails in these orders, the shortest of each kind with all its steps.
fn what_fails(
    seeds: impl ExactSizeIterator<Item = u64>,
    field: bool,
    ends: Ends,
) -> Option<String> {
    let orders = seeds.len();
    let begun = Instant::now();
    // The shortest of each kind of failure (what, and after which step), and the numbers of all.
    let mut failed: BTreeMap<String, (Vec<u64>, u64, String)> = BTreeMap::new();
    let go = |seed: u64, tell: bool| {
        std::panic::catch_unwind(|| World::new(seed, tell, field, ends).goes_through())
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
            let first = || (Vec::new(), seed, why.clone());
            let (all, shortest, said) = failed.entry(kind).or_insert_with(first);
            all.push(seed);
            if why.lines().count() < said.lines().count() {
                (*shortest, *said) = (seed, why);
            }
        }
    }
    if failed.is_empty() {
        println!("{orders} orders in {:?}", begun.elapsed());
        return None;
    }
    let mut kinds: Vec<_> = failed.into_iter().collect();
    kinds.sort_by_key(|(_, (_, _, said))| said.lines().count());
    let times: usize = kinds.iter().map(|(_, (all, _, _))| all.len()).sum();
    let mut told = format!("{times} of {orders} orders in {:?}\n", begun.elapsed());
    for (kind, (all, seed, _)) in &kinds {
        let times = all.len();
        let some = &all[..times.min(12)];
        told.push_str(&format!(
            "{times} times, the shortest is {seed}: {kind} {some:?}\n"
        ));
    }
    for (_, (_, seed, _)) in kinds.iter().take(12) {
        // Once more, with all there was.
        let said = go(*seed, true).err();
        let said = said.and_then(|why| why.downcast::<String>().ok());
        told.push_str(&format!("\n{seed}: {}\n", said.unwrap_or_default()));
    }
    Some(told)
}

/// So many orders are gone through at every run of the tests, in a fraction of a second. After
/// a change to how drafts are kept it is worth a few minutes to go through 100,000 of other
/// numbers once.
const ORDERS: u32 = 200;

/// Whatever comes first, no word of a draft is lost, doubled, or sent unseen.
#[test]
fn a_draft_survives_whatever_order_things_happen_in() {
    go_through((0..ORDERS).map(u64::from), &[Ends::WithNothing]);
}

/// Nor is what waited to be sent as a session ended for good, which is a draft in the store of
/// a later one before the app hears of that: whatever fails of what brings it there, and also
/// should that session end for good as well.
#[test]
fn what_waited_at_the_end_of_a_session_survives_whatever_order_things_happen_in() {
    go_through((0..ORDERS).map(u64::from), &[Ends::WhatWaits]);
}

/// Nor are the drafts of a session whose password was asked for again, and gave a new device: its
/// store is new, and the app hears of that only by what came back there.
#[test]
fn a_draft_survives_a_password_that_gives_a_new_device() {
    go_through((0..ORDERS).map(u64::from), &[Ends::OnNewDevices]);
}

/// Nor is what a start has brought back that ended in the middle, be it that the program was killed,
/// or that another page took over; nor what a run has stored that was killed.
#[test]
fn a_draft_survives_a_start_that_is_cut_short() {
    go_through((0..ORDERS).map(u64::from), &[Ends::CutShort]);
}

/// Nor is one because the drafts file could not be read in time as the app started, and is there
/// later: what the user has sent, deleted or changed since does not come back with it.
#[test]
fn a_draft_survives_a_drafts_file_that_is_read_late() {
    go_through((0..ORDERS).map(u64::from), &[Ends::WithASlowFolder]);
}

/// Each number stands for one order. Else one that fails here may go through at the next run, and
/// nobody finds out why.
#[test]
fn an_order_is_the_same_at_each_run() {
    for ends in [Ends::WhatWaits, Ends::CutShort, Ends::WithASlowFolder] {
        for (seed, field) in (0..ORDERS).flat_map(|seed| [(seed, false), (seed, true)]) {
            let [one, other] = [(), ()].map(|()| {
                let mut world = World::new(u64::from(seed), false, field, ends);
                world.goes_through();
                world.how_it_ends()
            });
            assert_eq!(one, other, "{seed}, {ends:?}");
        }
    }
}

/// Orders that lost a word, doubled one or sent it unseen, at one time or another. (A change of
/// what is done here makes other orders of the same numbers.)
const FAILED_ONCE: [u64; 180] = [
    77,
    109,
    200,
    206,
    346,
    376,
    406,
    530,
    649,
    901,
    1_060,
    1_835,
    2_559,
    2_951,
    3_226,
    3_258,
    3_391,
    3_624,
    4_007,
    4_185,
    4_925,
    4_942,
    5_095,
    5_099,
    5_140,
    5_485,
    5_584,
    5_669,
    6_360,
    6_375,
    8_735,
    10_102,
    10_385,
    10_443,
    10_462,
    10_871,
    11_899,
    12_052,
    12_412,
    12_685,
    14_391,
    14_767,
    17_060,
    17_718,
    19_729,
    20_379,
    20_591,
    22_214,
    22_639,
    23_095,
    23_223,
    25_488,
    25_628,
    25_960,
    26_190,
    27_062,
    28_239,
    28_825,
    29_489,
    33_566,
    36_823,
    38_925,
    44_690,
    55_594,
    75_699,
    76_388,
    91_809,
    97_162,
    105_938,
    107_921,
    109_227,
    118_362,
    119_674,
    129_812,
    149_328,
    154_876,
    203_447,
    232_329,
    265_024,
    271_673,
    291_336,
    2_048_389,
    2_053_775,
    2_071_950,
    2_093_948,
    10_017_655,
    10_036_072,
    10_037_850,
    10_042_466,
    10_045_085,
    10_047_505,
    20_005_206,
    20_021_819,
    20_030_259,
    20_083_117,
    700050601,
    1100061764,
    1400009310,
    6_762,
    15_430,
    17_401,
    19_337,
    23_401,
    31_133,
    38_821,
    51_331,
    19_919,
    94_440,
    82_778,
    95_854,
    77_543,
    66_030,
    16_877,
    3000011792,
    3000042962,
    3000066875,
    3000073261,
    3000099430,
    7000014521,
    7000042355,
    7000060209,
    7000062259,
    7000044482,
    7000068388,
    9000008254,
    11000030607,
    13000001375,
    13000003068,
    13000004246,
    13000008414,
    13000008826,
    13000009853,
    13000013564,
    13000065183,
    13000066325,
    13000082445,
    13000000981,
    13000005803,
    13000010072,
    13000018970,
    13000049807,
    13000060377,
    13000063204,
    13000064448,
    13000084293,
    13000093335,
    17000099278,
    7000003983,
    7000039795,
    17000016540,
    19000007638,
    19000007617,
    19000005875,
    19000008007,
    19000004160,
    19000012129,
    19000003007,
    19000018283,
    19000004915,
    19000013255,
    19000006125,
    19000015667,
    11000080712,
    11000083221,
    11000084140,
    11000099879,
    13000005893,
    13000039241,
    13000043752,
    13000081533,
    13000095955,
    13000097195,
    17000015149,
    17000016204,
    17000054156,
    19000054450,
    19000082089,
    19000091489,
    7000010977,
    7000066418,
];

#[test]
fn a_draft_survives_the_orders_that_lost_one_before() {
    let ends = [
        Ends::WithNothing,
        Ends::WhatWaits,
        Ends::OnNewDevices,
        Ends::CutShort,
        Ends::WithASlowFolder,
    ];
    go_through(FAILED_ONCE.into_iter(), &ends);
}
