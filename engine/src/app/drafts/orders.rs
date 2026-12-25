//! What happens to drafts in orders nobody thought of: the user, the worker, its store, the
//! drafts file and the end of a session take turns by the dice. Every word that is written is
//! one of its own, so that it can be told what became of it.
//!
//! What is not in it: a second account, a logout, a store that is replaced (`NeedLogin`), a
//! room that is left (its drafts go with it), files that are attached, a drafts file that
//! cannot be read, and a process that is killed.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedReceiver;

use super::late::{ME, listed};
use super::{
    App, ComposeMode, OfflineDraft, PendingDraftsFile, PendingDraftsLoad, Scope, is_slash_command,
    starts_with_slash,
};
use crate::action::{Action, Pane};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{
    ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget, below_stored,
};
use crate::modal::Modal;
use crate::model::{ItemRef, Message};

const ROOMS: [&str; 2] = ["!a:x", "!b:x"];
const ROOT: &str = "$e0";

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
    /// It was in the store, and an earlier run left another text for it in the drafts file.
    /// Should the user see it before the file is read, it is theirs again.
    Replaced,
}

/// What the worker knows of the stored draft of a conversation (`matrix::drafts::First`).
#[derive(Default)]
struct First {
    text: Option<String>,
    told: bool,
    asked: bool,
}

struct World {
    dice: Dice,
    /// The worker is quick: mostly all it was told is done before anything else happens.
    quick: bool,
    /// What was done so far, for the message of a failure; and what there was after it.
    steps: Vec<String>,
    tell: bool,
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,

    /// The worker runs, and the session is logged in.
    up: bool,
    session: bool,
    /// What it was told and has not done.
    queue: VecDeque<MatrixCmd>,
    /// What it said and the app has not heard.
    events: VecDeque<MatrixEvent>,
    /// Stored drafts that were read for the app, each by a task of its own.
    on_the_way: Vec<MatrixEvent>,
    store: HashMap<Scope, String>,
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
    /// Words that may be there twice, or once too often: they are in the store below a draft
    /// the app was not told before the worker went, so that it cannot know they are; or the
    /// user wrote on in a stored draft for which the drafts file has a newer text.
    loose: HashSet<String>,
    out: HashMap<u64, Vec<String>>,
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter(|word| {
        word.strip_prefix('w')
            .is_some_and(|n| n.parse::<u32>().is_ok())
    })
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
    fn new(seed: u64, tell: bool) -> Self {
        let (app, commands) = new_app();
        let mut dice = Dice(seed);
        let mut world = Self {
            quick: dice.one_in(2),
            dice,
            steps: Vec::new(),
            tell,
            app,
            commands,
            up: true,
            session: false,
            queue: VecDeque::new(),
            events: VecDeque::new(),
            on_the_way: Vec::new(),
            store: HashMap::new(),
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
            loose: HashSet::new(),
            out: HashMap::new(),
        };
        world.earlier_runs();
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
                let mut text = self.word(&scope);
                let below_stored = self.dice.one_in(2);
                if !below_stored && let Some(stored) = self.store.get(&scope) {
                    // The stored one was in view: it was written on, or something else instead.
                    if self.dice.one_in(2) {
                        text = format!("{stored} {text}");
                    } else {
                        self.words.get_mut(stored).expect("a word").1 = Fate::Replaced;
                    }
                }
                file.insert(scope, OfflineDraft { text, below_stored });
            }
        }
        if !file.is_empty() {
            self.file = Some(PendingDraftsFile::new(ME.to_owned(), file));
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
        self.events.push_back(MatrixEvent::LoggedIn {
            user_id: ME.to_owned(),
        });
        self.tell_rooms();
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
            let inner = match &command {
                MatrixCmd::InThread { command, .. } => command,
                command => command,
            };
            if let MatrixCmd::Send { message, send, .. } = inner {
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
                self.more_in_the_file(&words);
                self.out.insert(*send, words);
            }
            self.queue.push_back(command);
        }
    }

    /// The worker does what it was told first (`matrix::rooms`, `matrix::drafts`).
    fn work(&mut self) -> bool {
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
                if self.dice.one_in(6) {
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
        let first = self.firsts.entry(scope.clone()).or_default();
        first.asked = true;
        if !std::mem::replace(&mut first.told, true) {
            let text = first.text.get_or_insert(held).clone();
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
                below_stored(first.text.get_or_insert(held), &text)
            } else {
                *first = First {
                    told: true,
                    asked: first.asked,
                    text: None,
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
        match &event {
            MatrixEvent::LoggedIn { .. } => self.session = true,
            MatrixEvent::TextQueued(send) => {
                let words = self.out.remove(send).unwrap_or_default();
                for word in &words {
                    self.words.get_mut(word).expect("a word").1 = Fate::Sent;
                }
                self.more_in_the_file(&words);
            }
            MatrixEvent::TextNotSent { .. } => self.wrote_before_the_file(),
            _ => {}
        }
        self.app.on_matrix(event);
        self.drain();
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
        self.hear(event);
        true
    }

    /// What the terminal's loop does each time around (`PendingDraftsIo::start_requested`).
    fn turn(&mut self) {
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
                self.behind_something();
                self.app.clear_pending_drafts_file_locked();
                self.app.restore_and_flush_pending_drafts(&user, drafts);
                self.drain();
            }
            Some(_) => self.app.no_pending_drafts_file(),
            None => {}
        }
    }

    /// The worker ends where it is: some of what it was told is done, the rest never.
    fn worker_ends(&mut self) {
        for _ in 0..self.dice.below(self.queue.len() + 1) {
            self.work();
        }
        self.queue.clear();
        // It was in the middle of the last one.
        if self.dice.one_in(3) {
            self.events.pop_back();
        }
        while !self.on_the_way.is_empty() && self.dice.one_in(2) {
            let event = self.on_the_way.swap_remove(0);
            self.hear(event);
        }
        while self.hear_next() {}
        self.below_the_unknown();
        self.queue.clear();
        self.on_the_way.clear();
        self.firsts.clear();
        self.out.clear();
    }

    /// The session ends: what went below a stored draft that the app does not know.
    fn below_the_unknown(&mut self) {
        for (scope, first) in &self.firsts {
            if first.text.is_some() && !self.app.drafts.told.contains(scope) {
                let held = self.store.get(scope).map(String::as_str);
                self.loose
                    .extend(words_of(held.unwrap_or_default()).map(str::to_owned));
            }
        }
    }

    /// The text of the drafts file comes: a stored draft that it was to replace, and that is
    /// behind an edit or a command by now, stays.
    fn behind_something(&mut self) {
        let app = &self.app;
        let aside = app.drafts.aside.values().map(|aside| aside.text.as_str());
        let stashed = Self::scopes();
        let stashed = stashed.iter().map(|scope| app.attach.stashed(scope));
        let behind = aside.chain(stashed).chain(app.edit_stash.as_deref());
        // Or that was left with something written below it.
        let left = Self::scopes().map(|scope| {
            let waiting = app.waiting_draft(&scope).unwrap_or_default();
            let as_it_came = app.drafts.stored.get(&scope) == Some(&waiting)
                && !app.drafts.sent_by_us.contains_key(&scope);
            let left = app.attach_scope().as_ref() != Some(&scope) && !as_it_came;
            left.then_some(waiting).unwrap_or_default()
        });
        for word in behind
            .chain(left.iter().map(String::as_str))
            .flat_map(words_of)
        {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            // (Also what the text of the file has as well.)
            self.loose.insert(word.to_owned());
        }
    }

    fn worker_is_back(&mut self) {
        let (handle, commands) = MatrixHandle::for_test();
        self.app.attach_worker(handle);
        self.commands = commands;
        self.up = true;
        self.log_in(false);
    }

    fn must_log_in_again(&mut self) {
        self.worker_ends();
        self.app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: ME.into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        });
        self.drain();
        self.queue.clear();
        self.app.modal = None;
        self.session = false;
        // The rooms come anew.
        self.listed.clear();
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
        if self.app.offline_drafts.unmerged_file.is_some() {
            // (Read while there was no worker: it is put where the drafts are now.)
            self.behind_something();
        }
        if let Some(owner) = self.app.pending_drafts_to_read_before_quit()
            && let PendingDraftsLoad::Ready(drafts) = self.load(&owner)
        {
            self.behind_something();
            self.app.keep_unmerged_pending_drafts(&owner, drafts);
            self.drain();
            self.tell_all();
        }
        if let Some(file) = self.app.take_unsaved_drafts_for_quit() {
            self.write_file(file);
        }
        self.tell_all();
        if self.up {
            while self.app.texts_out() && (self.work() | self.hear_next()) {}
            self.app.shut_down_worker();
            self.drain();
            if self.session {
                while self.work() {}
            }
            self.below_the_unknown();
            while let Some(event) = self.events.pop_front() {
                let of_a_draft = matches!(
                    event,
                    MatrixEvent::DraftSaved { .. } | MatrixEvent::DraftNotSaved { .. }
                );
                if of_a_draft {
                    self.app.on_matrix(event);
                }
            }
        }
        if let Some(left) = self.app.take_pending_drafts_at_close() {
            self.write_file(left);
        }
        self.only_a_part_is_in_the_file();
        self.tell_all();
        (self.app, self.commands) = new_app();
        self.up = true;
        self.session = false;
        self.queue.clear();
        self.events.clear();
        self.out.clear();
        self.change = None;
        self.reading = None;
        self.read = None;
        self.in_view.clear();
        self.listed.clear();
        self.full &= !calm;
        self.log_in(calm);
    }

    /// The user took a part of a stored draft away, and only the drafts file knows. The next
    /// start cannot tell that from a file whose text was stored, and written on, before it
    /// could be removed: it keeps the longer one.
    fn only_a_part_is_in_the_file(&mut self) {
        for draft in self.file.iter().flat_map(|file| &file.drafts) {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let stored = self.store.get(&scope).map_or("", String::as_str);
            if super::holds(stored, &draft.text) {
                let gone = words_of(stored).filter(|word| !draft.text.contains(word));
                self.loose.extend(gone.map(str::to_owned));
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
            told.into_iter().for_each(|event| self.hear(event));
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
            self.key(KeyCode::Char(c), KeyModifiers::NONE);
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
        for word in words_of(self.app.composer.text()) {
            let fate = &mut self.words.get_mut(word).expect("a word").1;
            if *fate == Fate::Replaced {
                *fate = Fate::Open;
            }
            self.in_view.insert(word.to_owned());
        }
    }

    /// Something was written, or came back, before the drafts file was read: what the store
    /// has, or the user has made of it, stays beside what the file has of it.
    fn wrote_before_the_file(&mut self) {
        let app = &self.app;
        if app.offline_drafts.is_file_applied_for(ME) {
            return;
        }
        let file = self.file.iter().flat_map(|file| &file.drafts);
        let in_file: HashSet<&str> = file.clone().flat_map(|it| words_of(&it.text)).collect();
        for scope in Self::scopes() {
            let mut newer = file.clone();
            let newer = newer.any(|it| (&it.room_id, &it.thread) == (&scope.0, &scope.1));
            let open = app.attach_scope().as_ref() == Some(&scope);
            let there = match open {
                true => Some(app.draft_text(&scope)),
                false => app.waiting_draft(&scope),
            };
            let there = there.unwrap_or_default();
            // (It may be on its way.)
            let stored = self.store.get(&scope).map_or("", String::as_str);
            let written = words_of(&there).any(|word| !stored.contains(word));
            if open || written {
                let twice = words_of(&there).chain(words_of(stored));
                let twice = twice.filter(|word| {
                    let gone = self.words[*word].1 != Fate::Written;
                    in_file.contains(word) || newer && gone
                });
                self.loose.extend(twice.map(str::to_owned));
            }
        }
    }

    fn editing(&self) -> bool {
        matches!(self.app.compose_mode, ComposeMode::Edit(_))
    }

    /// A word into the composer: one that is no draft if an edit or a command is there.
    fn type_word(&mut self) {
        let Some(scope) = self.app.attach_scope() else {
            return;
        };
        self.perform(Action::Focus(Pane::Composer));
        let before = self.app.composer.text().to_owned();
        let text = before.as_str();
        let elsewhere = self.editing() || is_slash_command(text);
        let n = self.words.len();
        let word = format!("{}{n}", if elsewhere { 'c' } else { 'w' });
        if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            if !elsewhere && self.dice.one_in(4) {
                self.perform(Action::Newline);
                self.perform(Action::Newline);
            } else {
                self.type_text(" ");
            }
        }
        self.type_text(&word);
        // (Where the app has just moved the keys, nothing is typed.)
        let mut there = self.app.composer.text().split_whitespace();
        let there = there.any(|there| there == word);
        if self.dice.one_in(3) {
            self.type_text(" ");
        }
        self.steps.push(format!("  {word} there: {there}"));
        if there && !elsewhere {
            self.in_view.insert(word.clone());
            self.words.insert(word, (scope, Fate::Written));
        }
        // (A new line alone is something written, too.)
        if self.app.composer.text() != before {
            self.see();
            self.wrote_before_the_file();
        }
    }

    /// The words in the composer, or waiting there for an `/upload`, that `what` takes away.
    fn taken_by(&mut self, what: impl FnOnce(&mut Self)) -> Vec<String> {
        let there = |app: &App| {
            let caption = app.attach_scope();
            let caption = caption.map(|scope| app.attach.stashed(&scope).to_owned());
            super::above(&caption.unwrap_or_default(), app.composer.text())
        };
        let before = there(&self.app);
        what(self);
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
        }
    }

    fn given_up(&mut self, words: &[String], fate: Fate) {
        for word in words {
            if !self.in_view.contains(word) {
                self.fail(&format!("{word} was deleted and never in view"));
            }
            self.words.get_mut(word).expect("a word").1 = fate;
        }
        self.more_in_the_file(words);
    }

    /// `words` are gone, but the drafts file, which was not read yet, has a text with them.
    fn more_in_the_file(&mut self, words: &[String]) {
        if !self.app.offline_drafts.is_file_applied_for(ME) {
            let file = self.file.iter().flat_map(|file| &file.drafts);
            let in_file: HashSet<&str> = file.flat_map(|draft| words_of(&draft.text)).collect();
            let more = words.iter().filter(|word| in_file.contains(word.as_str()));
            self.loose.extend(more.cloned());
        }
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
        self.wrote_before_the_file();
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
        let step = self.dice.below(22);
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
            _ => "stored after a second",
        };
        self.steps.push(said.to_owned());
        let place = self.app.attach_scope();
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
                    match self.dice.below(4) {
                        0 => self.perform(Action::Attach),
                        n => self
                            .app
                            .stash_draft_for_command(["/poll ", "/me ", "/upload "][n - 1]),
                    }
                    self.type_word();
                }
            }
            17 => {
                let control = KeyModifiers::CONTROL;
                let edit = self.editing();
                let taken = self.taken_by(|world| world.key(KeyCode::Char('c'), control));
                if !edit {
                    self.given_up(&taken, Fate::Deleted);
                }
            }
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
            _ => {
                self.app.save_idle_draft(Duration::ZERO);
                self.drain();
            }
        }
        if step != 20 && self.app.attach_scope() != place {
            // The user went there. (The chat opens by itself: what is in it is new to them.)
            self.see();
        }
    }

    // ----- the rest ----------------------------------------------------------------

    fn step(&mut self) {
        // While the login form is open the keys are its own.
        if self.session && self.dice.one_in(2) {
            self.user();
        } else {
            let step = self.dice.below(40);
            let said = match step {
                0..12 => "the worker works",
                12..24 => "the app hears",
                24..28 => "a stored draft arrives",
                28..30 => "the file is read",
                30..32 => "what was read arrives",
                32 => "the file is changed",
                33 => "a room is listed",
                34 => "the store is full, or not any more",
                35 => "the worker crashes",
                36 | 37 => "the worker is back, or the user logged in again",
                38 => "log in again",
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
                        self.worker_ends();
                        self.up = false;
                        self.app.on_worker_crashed(true);
                    }
                }
                36 | 37 => {
                    if !self.up {
                        self.worker_is_back();
                    } else if !self.session && self.events.is_empty() {
                        self.log_in(false);
                    }
                }
                38 => {
                    if self.up && self.session && self.app.worker_live() {
                        self.must_log_in_again();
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
        for command in &self.queue {
            let command = match command {
                MatrixCmd::InThread { command, .. } => command,
                command => command,
            };
            if let MatrixCmd::SaveDraft { text, .. } = command {
                places.push(text.clone());
            }
        }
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
        let found = self.found_at_a_calm_start();
        self.steps.push(format!("found: {}", listing(&found)));
        for (word, (home, fate)) in self.words.clone() {
            for (scope, text) in &found {
                let times = words_of(text).filter(|there| **there == word).count();
                let loose = self.loose.contains(&word);
                let right = match fate {
                    _ if *scope != home => times == 0,
                    Fate::Written => times == 1 || loose && times > 1,
                    Fate::Open => times <= 1 || loose,
                    Fate::Sent | Fate::Deleted | Fate::Replaced => times == 0 || loose,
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
        // (A command that is written beside a draft is not kept.)
        let again = self.found_at_a_calm_start();
        let words = |found: &[(Scope, String)]| -> Vec<Vec<String>> {
            let each = found.iter().map(|(_, text)| words_of(text));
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

/// Goes through an order of up to 60 steps for each number.
fn go_through(seeds: impl ExactSizeIterator<Item = u64>) {
    let orders = seeds.len();
    let begun = Instant::now();
    // The shortest of each kind of failure (what, and after which step), and how many.
    let mut failed: BTreeMap<String, (usize, u64, String)> = BTreeMap::new();
    let go = |seed: u64, tell: bool| {
        std::panic::catch_unwind(|| {
            let mut world = World::new(seed, tell);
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
    go_through((0..ORDERS).map(u64::from));
}

/// Orders that lost a word, doubled one or sent it unseen, at one time or another. (A change of
/// what is done here makes other orders of the same numbers.)
const FAILED_ONCE: [u64; 52] = [
    296, 1_357, 1_439, 1_762, 2_367, 2_636, 3_168, 3_926, 5_078, 5_654, 6_240, 6_531, 6_913, 7_124,
    8_316, 9_358, 10_098, 10_142, 11_242, 11_919, 12_117, 12_416, 12_648, 13_582, 13_786, 15_131,
    15_753, 18_494, 19_163, 19_423, 19_574, 20_699, 21_279, 21_428, 21_711, 21_983, 22_045, 22_237,
    24_234, 25_820, 29_379, 29_738, 1_003_206, 1_022_586, 1_030_079, 1_039_038, 1_048_515,
    1_053_849, 5_030_057, 5_046_477, 7_021_170, 9_034_364,
];

#[test]
fn a_draft_survives_the_orders_that_lost_one_before() {
    go_through(FAILED_ONCE.into_iter());
}
