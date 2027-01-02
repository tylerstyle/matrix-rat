//! A page of the browser goes before the store has confirmed the last drafts, and the next one has them
//! from what that left (`app/drafts/reload.rs`).

use std::collections::{HashSet, VecDeque};

use super::*;
use crate::app::drafts::IDLE;
use crate::platform::Platform;
use crate::time::given::GivenClock;

/// What a page leaves behind: what the store has by then, and what is in the browser's storage.
struct Left {
    store: Store,
    kept: Option<String>,
}

/// A page whose worker has not said yet who is logged in.
fn page(left: Left, scope: &Scope) -> (Run, Option<String>) {
    let mut run = Run::not_logged_in(left.store, scope.clone());
    run.store.first.clear();
    run.app.set_platform(Platform::Browser);
    if let Some(kept) = &left.kept {
        assert!(run.app.keep_what_a_page_left(kept));
    }
    (run, left.kept)
}

/// The next page, with its login. What was left is in the browser's storage until the store says
/// that it has it.
fn next_page(left: Left, scope: &Scope) -> Run {
    let (mut run, _) = page(left, scope);
    run.log_in();
    run
}

/// The first page there is. The store holds [`OLD`] for the room, or a thread of it.
fn first_page(thread: bool) -> Run {
    let run = Run::new(thread);
    let left = Left {
        store: run.store,
        kept: None,
    };
    let mut run = next_page(left, &run.scope);
    run.app.take_what_still_waits();
    run
}

/// What is in the browser's storage once the page of `app` has gone, if `before` was there.
fn kept_of(app: &mut App, before: Option<String>) -> Option<String> {
    match app.drafts_of_a_page_that_goes() {
        None => before,
        Some(left) => left.into_iter().next(),
    }
}

impl Run {
    /// The page goes. The store has not done what it was asked for since the worker had its turn
    /// last, and never will.
    fn goes(mut self) -> Left {
        Left {
            kept: kept_of(&mut self.app, None),
            store: self.store,
        }
    }

    /// The page goes, and the store is done all the same. Nobody hears of that.
    fn goes_and_the_store_is_done(mut self) -> Left {
        let kept = kept_of(&mut self.app, None);
        self.work();
        Left {
            kept,
            store: self.store,
        }
    }

    /// The store tells its draft, unless it was written over, and is done with everything.
    fn is_done(&mut self) {
        self.work();
        if !self.app.drafts.told.contains(&self.scope) {
            self.answer();
        }
        self.pause();
    }
}

/// The session fails, and begins anew in the same page. What it was asked for and has not done is
/// not done any more.
fn begins_anew(run: &mut Run) {
    while run.commands.try_recv().is_ok() {}
    run.store.first.clear();
    run.app.on_matrix(MatrixEvent::SessionRestarting);
    run.app
        .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
}

/// The user has seen the stored draft and writes on.
fn writes_on(run: &mut Run, text: &str) {
    run.answer();
    run.app.after_a_pause();
    run.type_text(text);
}

#[test]
fn a_draft_that_the_store_did_not_get_is_there_after_a_reload() {
    for thread in [false, true] {
        let mut run = first_page(thread);
        let scope = run.scope.clone();
        writes_on(&mut run, " and more");
        let left = run.goes();
        assert_eq!(left.store.held(&scope), OLD, "the store has the older one");
        let mut run = next_page(left, &scope);
        run.is_done();
        assert_eq!(run.composer(), "the old draft and more", "{thread}");
        assert_eq!(run.held(), "the old draft and more", "{thread}");
        // From here on it is the store's, and nothing is left.
        assert_eq!(run.app.take_what_still_waits(), Some(Vec::new()));
        assert!(run.goes().kept.is_none());
    }
}

/// The store has it as well, for it was done as the page went: it is no second draft.
#[test]
fn a_draft_that_the_store_did_get_as_the_page_went_is_there_once() {
    for seen in [true, false] {
        let mut run = first_page(false);
        let scope = run.scope.clone();
        if seen {
            writes_on(&mut run, " and more");
        } else {
            run.type_text("and more");
        }
        let left = run.goes_and_the_store_is_done();
        assert!(
            left.kept.is_some(),
            "the page did not hear that it is stored"
        );
        let mut run = next_page(left, &scope);
        run.is_done();
        let whole = if seen {
            "the old draft and more"
        } else {
            "the old draft\n\nand more"
        };
        assert_eq!((run.composer(), run.held()), (whole, whole));
    }
}

/// The session began anew before the store had told its draft, which has an earlier form of what the
/// user wrote below it. What they see then is what the next page shows, no more and no less, if the
/// store takes nothing until then: also if the page goes without a word, and only what it has written
/// down by then is left (`App::take_what_still_waits`).
#[test]
fn what_a_page_shows_after_the_session_began_anew_is_in_the_next_one() {
    let old = |below: &str| format!("{OLD}\n\n{below}");
    // What the store had before "v1", what the user makes of that, and what is shown. (It is handed
    // over once more by then, and nobody can tell any more what it took the place of: so all of it
    // is shown.)
    let cases = [
        ("", "v1 ", "v1 ".to_owned()),
        (OLD, "v2", old("v1\n\nv2")),
        (OLD, "", old("v1")),
    ];
    for (at, without_a_word) in (0..cases.len()).flat_map(|at| [(at, false), (at, true)]) {
        let (stored, now, shown) = &cases[at];
        let case = format!("{stored:?}, {now:?}, {without_a_word}");
        let mut run = first_page(false);
        let scope = run.scope.clone();
        run.store.held.insert(scope.clone(), (*stored).to_owned());
        run.pause();
        run.field("v1");
        run.pause();
        let held = below_stored(stored, "v1");
        assert_eq!(run.held(), held, "{case}");
        run.field(now);
        run.app.save_idle_draft(Duration::ZERO);
        begins_anew(&mut run);
        // (It tells its draft before it takes what it is given once more.)
        run.app.on_matrix(MatrixEvent::Draft {
            room_id: scope.0.clone(),
            thread: None,
            text: held,
        });
        assert_eq!(run.composer(), shown, "{case}");
        let left = if without_a_word {
            let kept = run.app.take_what_still_waits().unwrap();
            let kept = kept.into_iter().next();
            let store = run.store;
            Left { kept, store }
        } else {
            run.goes()
        };
        let mut run = next_page(left, &scope);
        run.is_done();
        assert_eq!((run.composer(), run.held()), (&**shown, &**shown), "{case}");
    }
}

/// The store has a draft that the user has not seen: nothing of the two is lost.
#[test]
fn a_draft_left_by_a_page_goes_below_one_that_was_not_seen() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    run.type_text("and more");
    let mut run = next_page(run.goes(), &scope);
    run.is_done();
    assert_eq!(run.composer(), "the old draft\n\nand more");
    assert_eq!(run.held(), "the old draft\n\nand more");
}

/// One that was deleted does not come back out of the store.
#[test]
fn a_draft_deleted_right_before_a_reload_stays_deleted() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    run.answer();
    run.app.after_a_pause();
    run.clear();
    let left = run.goes();
    assert_eq!(left.store.held(&scope), OLD);
    let mut run = next_page(left, &scope);
    run.is_done();
    assert_eq!((run.composer(), run.held()), ("", ""));
}

/// Only what the store says of the draft as it is now counts: an earlier one was stored, or was
/// refused, and the page has written more since.
#[test]
fn only_the_answer_to_the_last_draft_of_a_conversation_counts() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    run.answer();
    run.app.after_a_pause();
    // (As the page is hidden: that waits for no answer.)
    let handed = |run: &mut Run| {
        run.app.flush_draft();
        let commands = std::iter::from_fn(|| run.commands.try_recv().ok());
        let saves = commands.filter_map(|command| match command {
            MatrixCmd::SaveDraft { save, .. } => Some(save),
            _ => None,
        });
        saves.last().expect("it was handed over")
    };
    let saved = |save| MatrixEvent::DraftSaved {
        room_id: "!a:x".to_owned(),
        thread: None,
        save,
    };
    let refused = |save| MatrixEvent::DraftNotSaved {
        room_id: "!a:x".to_owned(),
        thread: None,
        save,
    };
    run.type_text(" one");
    let one = handed(&mut run);
    run.type_text(" two");
    let two = handed(&mut run);
    assert!(two > one);
    run.app.on_matrix(saved(one));
    run.app.on_matrix(refused(one));
    assert!(run.app.drafts.unsaved.is_empty());
    let left = kept_of(&mut run.app, None).expect("the last one is not stored");
    assert!(left.contains("the old draft one two"));
    run.app.on_matrix(saved(two));
    assert!(kept_of(&mut run.app, None).is_none());

    // What the store refuses is left until it has taken it after all.
    run.type_text(" three");
    let three = handed(&mut run);
    run.app.on_matrix(refused(three));
    let left = kept_of(&mut run.app, None).expect("it was refused");
    assert!(left.contains("one two three"));

    // A logout, and a login in the same page: an answer from before is for nobody.
    run.app.offline_drafts.clear();
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    run.type_text(" four");
    let four = handed(&mut run);
    assert!(four > three, "the count goes on");
    run.app.on_matrix(saved(three));
    assert!(kept_of(&mut run.app, None).is_some());

    // Nothing is left of a room that is gone, whatever the store says of it.
    run.app.forget_room_drafts(&scope.0);
    assert!(run.app.offline_drafts.file_waits.is_empty());
    run.app.on_matrix(refused(four));
    assert!(run.app.drafts.unsaved.is_empty());
}

/// Two quick reloads: the second page goes before the worker has said who is logged in. It has not
/// heard of the draft, and leaves it as it found it.
#[test]
fn a_draft_outlives_a_page_that_goes_before_its_login() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    writes_on(&mut run, " and more");
    let (mut second, found) = page(run.goes(), &scope);
    let kept = kept_of(&mut second.app, found);
    let store = second.store;
    let mut third = next_page(Left { store, kept }, &scope);
    // And once more, after the login, and before the store has done anything.
    third.app.take_what_still_waits();
    let mut fourth = next_page(third.goes(), &scope);
    fourth.is_done();
    assert_eq!(fourth.composer(), "the old draft and more");
    assert_eq!(fourth.held(), "the old draft and more");
}

/// As the store takes what was left, the rest stays, as it is by then.
#[test]
fn what_was_left_goes_as_the_store_takes_it() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    writes_on(&mut run, " and more");
    run.app.perform(Action::OpenRoom(1));
    run.app.perform(Action::Focus(Pane::Composer));
    run.type_text("for b");
    let mut run = next_page(run.goes(), &scope);
    let left = run.app.take_what_still_waits().expect("it is written anew");
    assert!(left[0].contains("the old draft and more") && left[0].contains("for b"));
    assert!(run.app.take_what_still_waits().is_none(), "nothing changed");
    let save = run.app.hand_over_for_test("!a:x", None);
    run.app.on_matrix(MatrixEvent::DraftSaved {
        room_id: "!a:x".to_owned(),
        thread: None,
        save,
    });
    let left = run.app.take_what_still_waits().expect("one is stored");
    assert!(!left[0].contains("the old draft") && left[0].contains("for b"));
}

/// Another account gets nothing of it, and it goes.
#[test]
fn what_a_page_left_is_for_its_own_account() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    writes_on(&mut run, " and more");
    let (mut run, _) = page(run.goes(), &scope);
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:x".to_owned(),
    });
    run.app
        .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
    assert_eq!(run.composer(), "");
    assert!(run.commands.try_recv().is_ok());
    while let Ok(command) = run.commands.try_recv() {
        assert!(!matches!(command, MatrixCmd::SaveDraft { .. }));
    }
    assert_eq!(run.app.take_what_still_waits(), Some(Vec::new()));
    assert!(run.app.offline_drafts.unmerged_file.is_none());
}

/// A logout takes it, also while the page that found it was not that far yet. At the login screen
/// nothing is left that was not there.
#[test]
fn a_logout_takes_what_a_page_left() {
    let mut run = first_page(false);
    writes_on(&mut run, " and more");
    run.app.flush_draft();
    assert!(!run.app.take_pending_drafts_remove_request());
    run.app.forget_what_the_account_kept();
    assert!(run.app.take_pending_drafts_remove_request());
    assert!(run.app.drafts_of_a_page_that_goes().is_none());

    let mut run = first_page(false);
    writes_on(&mut run, " and more");
    run.must_log_in_again();
    assert!(run.app.drafts_of_a_page_that_goes().is_none());
}

/// The server has ended the session. What a page left comes back once the same account logs in
/// again, below what its new store may have.
#[test]
fn what_a_page_left_outlives_the_end_of_the_session_in_the_next_page() {
    let mut run = first_page(false);
    let scope = run.scope.clone();
    writes_on(&mut run, " and more");
    let (mut run, _) = page(run.goes(), &scope);
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.store.held = [(scope.clone(), "what waited".to_owned())].into();
    run.app.on_matrix(MatrixEvent::DraftsCameBack {
        places: Some(vec![scope]),
        note: None,
    });
    run.log_in();
    run.is_done();
    assert_eq!(run.composer(), "what waited\n\nthe old draft and more");
    assert_eq!(run.held(), "what waited\n\nthe old draft and more");
}

/// A message that was sent right before the page went. Until the send queue holds it, it is the
/// draft it was, and there again; from then on it is not.
#[test]
fn a_message_sent_right_before_a_reload_is_a_draft_only_until_it_is_queued() {
    for queued in [false, true] {
        let mut run = first_page(false);
        let scope = run.scope.clone();
        writes_on(&mut run, " and more");
        run.pause();
        assert_eq!(run.held(), "the old draft and more");
        run.key(KeyCode::Enter);
        assert_eq!(run.composer(), "");
        if queued {
            // (What the store is told after that, it does not do any more.)
            let send = run.app.drafts.last_send();
            run.app.on_matrix(MatrixEvent::TextQueued(send));
        }
        let left = run.goes();
        assert_eq!(left.store.held(&scope), "the old draft and more");
        let mut run = next_page(left, &scope);
        run.is_done();
        let there = if queued { "" } else { "the old draft and more" };
        assert_eq!((run.composer(), run.held()), (there, there), "{queued}");
    }
}

/// The terminal app has a file for that, which holds only what no worker took.
#[test]
fn the_terminal_app_leaves_nothing_that_way() {
    let scope = ("!a:x".to_owned(), None);
    let mut run = Run::with_file(Run::old_one(&scope), scope, &[(KEPT, false)]);
    run.work();
    run.app.perform(Action::OpenRoom(1));
    run.app.perform(Action::Focus(Pane::Composer));
    run.type_text("for b");
    run.app.flush_draft();
    assert!(run.app.offline_drafts.file_waits.is_empty());
}

/// A draft that the worker is to store: its text, whether it goes below the one that is there, and its
/// number.
type Saved = (String, bool, u64);

/// A page that goes again and again, and a worker that is done or not, by the dice. The user never
/// loses a word, sees none twice, and none that was deleted comes back. (For those twice see [`Pages::unsure`].)
struct Pages {
    clock: GivenClock,
    dice: super::super::orders::Dice,
    run: Run,
    found: Option<String>,
    queue: VecDeque<(Scope, Option<Saved>)>,
    events: VecDeque<MatrixEvent>,
    /// The conversations whose stored draft this page was told, or has written over.
    told: HashSet<Scope>,
    /// The draft of each conversation as it is to be, and as the store had it when this page began.
    right: HashMap<Scope, String>,
    before: HashMap<Scope, String>,
    /// Those of which a page left a draft without having been told the stored one. It goes below
    /// that; and if the store was given it after all, and the user writes on before they are told,
    /// nobody can tell any more which of it is the store's. So an earlier state of it may stand
    /// above it: no word of it is lost, and that is all that can be said.
    unsure: HashSet<Scope>,
    /// The session began anew in this page: the store tells its drafts once more, also those that
    /// the user has seen.
    anew: bool,
    words: usize,
    steps: Vec<String>,
}

fn places() -> [Scope; 3] {
    let place = |room: &str, thread: Option<&str>| (room.to_owned(), thread.map(str::to_owned));
    [
        place("!a:x", None),
        place("!b:x", None),
        place("!a:x", Some("$e0")),
    ]
}

impl Pages {
    fn new(seed: u64) -> Self {
        let held: HashMap<Scope, String> = places()
            .into_iter()
            .zip(["of a", "of b"].map(str::to_owned))
            .collect();
        let right = held.clone();
        let store = Store {
            held,
            ..Store::default()
        };
        let left = Left { store, kept: None };
        Self {
            clock: GivenClock::start(),
            dice: super::super::orders::Dice(seed),
            run: next_page(left, &places()[0]),
            found: None,
            queue: VecDeque::new(),
            events: VecDeque::new(),
            told: HashSet::new(),
            unsure: HashSet::new(),
            before: right.clone(),
            right,
            anew: false,
            words: 0,
            steps: Vec::new(),
        }
    }

    /// What the app asked the worker for.
    fn drain(&mut self) {
        while let Ok(command) = self.run.commands.try_recv() {
            let (thread, command) = match command {
                MatrixCmd::InThread { root, command } => (Some(root), *command),
                command => (None, command),
            };
            self.queue.extend(match command {
                MatrixCmd::OpenRoom { room_id, .. } => Some(((room_id, None), None)),
                MatrixCmd::OpenThread { room_id, root, .. } => Some(((room_id, Some(root)), None)),
                MatrixCmd::SaveDraft {
                    room_id,
                    text,
                    below_stored,
                    save,
                } => Some(((room_id, thread), Some((text, below_stored, save)))),
                _ => None,
            });
        }
    }

    fn work(&mut self) -> bool {
        self.drain();
        let Some((scope, save)) = self.queue.pop_front() else {
            return false;
        };
        let (room_id, thread) = scope.clone();
        if let Some((text, below, save)) = save {
            self.run.store.save(scope.clone(), text, below);
            if !below {
                self.told.insert(scope);
            }
            self.events.push_back(MatrixEvent::DraftSaved {
                room_id,
                thread,
                save,
            });
        } else if self.told.insert(scope.clone()) {
            let text = self.run.store.first(&scope);
            self.events.push_back(MatrixEvent::Draft {
                room_id,
                thread,
                text,
            });
        }
        true
    }

    fn hear(&mut self) -> bool {
        let Some(event) = self.events.pop_front() else {
            return false;
        };
        self.run.app.on_matrix(event);
        true
    }

    /// The draft of the open conversation: what the user sees there, and above it what the store
    /// has and has not told yet.
    fn now(&self) -> (Scope, String) {
        let scope = self.run.app.attach_scope().unwrap();
        let seen = self.run.composer();
        let before = self.before.get(&scope).map_or("", String::as_str);
        let now = match self.is_told() {
            true => seen.to_owned(),
            false => below_stored(before, seen),
        };
        (scope, now)
    }

    fn is_told(&self) -> bool {
        let scope = self.run.app.attach_scope().unwrap();
        self.run.app.drafts.told.contains(&scope)
    }

    /// As in life: the worker tells at once what it has for the open conversation.
    fn is_soon_told(&mut self) -> bool {
        while !self.is_told() && (self.work() | self.hear()) {}
        self.run.app.after_a_pause();
        self.is_told()
    }

    fn types(&mut self) {
        self.words += 1;
        let word = format!(" w{}", self.words);
        self.run.type_text(&word);
        let (scope, now) = self.now();
        let right = self.right.entry(scope.clone()).or_default();
        match self.unsure.contains(&scope) {
            true => right.push_str(&word),
            false => *right = now,
        }
    }

    /// The user writes on without a pause, for longer than anything waits for one: what they began
    /// with is with the store by then, or it has still to answer to a draft before that.
    fn types_on(&mut self) {
        let (first, scope) = (self.words + 1, self.now().0);
        for _ in 0..12 {
            self.types();
            self.clock.pass(Duration::from_millis(500));
            self.run.app.save_idle_draft(IDLE);
            if self.dice.one_in(3) {
                self.work();
            }
            if self.dice.one_in(3) {
                self.hear();
            }
        }
        // (What the store said last is heard, and its next tick comes.)
        self.run.app.save_idle_draft(IDLE);
        let waits = self.run.app.offline_drafts.unanswered_since(&scope);
        let first = format!("w{first}");
        let mut held = self.run.store.held(&scope).split_whitespace();
        let is_there = held.any(|word| word == first);
        let steps = self.steps.join("\n");
        assert!(
            waits.is_some() || is_there,
            "{first} is not stored\n{steps}"
        );
    }

    fn deletes(&mut self) {
        self.run.clear();
        let (scope, now) = self.now();
        self.unsure.remove(&scope);
        self.right.insert(scope, now);
    }

    /// Nobody has changed it since.
    fn is_right(&self, scope: &Scope, now: &str) {
        let right = self.right.get(scope).map_or("", String::as_str);
        let steps = self.steps.join("\n");
        if self.unsure.contains(scope) {
            let is_there = |word: &str| now.split_whitespace().any(|there| there == word);
            let is_right = right.split_whitespace().all(is_there);
            assert!(is_right, "{scope:?}: {now:?} for {right:?}\n{steps}");
        } else {
            assert_eq!(now, right, "{scope:?}:\n{steps}");
        }
    }

    fn is_still_right(&self) {
        let (scope, now) = self.now();
        self.is_right(&scope, &now);
    }

    fn open(&mut self, at: usize) {
        self.run.app.perform(Action::CloseThread);
        self.run.app.perform(Action::OpenRoom(at % 2));
        if at == 2 {
            let message = |n: usize| Message {
                id: n.to_string(),
                item: Some(ItemRef::Event(format!("$e{n}"))),
                sender: "ann".to_owned(),
                body: format!("line {n}"),
                ..Message::default()
            };
            self.run.app.rooms[0].messages = vec![message(0), message(1)];
            self.run.app.open_thread(0);
        }
        assert_eq!(self.run.app.attach_scope(), Some(places()[at].clone()));
        self.run.app.perform(Action::Focus(Pane::Composer));
        self.run.app.after_a_pause();
        if self.anew {
            self.is_soon_told();
        }
        self.is_still_right();
    }

    /// The session begins anew. Where the store had not told its draft yet, nobody knows any more
    /// what of it was written in this page.
    fn begins_anew(&mut self) {
        for _ in 0..self.dice.below(4) {
            self.work();
        }
        while self.hear() {}
        let told = &self.run.app.drafts.told;
        let unseen = places().into_iter().filter(|it| !told.contains(it));
        self.unsure.extend(unseen);
        self.queue.clear();
        self.told.clear();
        begins_anew(&mut self.run);
        self.before.clone_from(&self.run.store.held);
        self.anew = true;
        if !self.unsure.contains(&self.now().0) {
            self.is_soon_told();
        }
        self.is_still_right();
    }

    /// The page goes. The worker may be done with a part of what it was told before it is gone, and
    /// the next page may go before its login.
    fn reload(&mut self) {
        let mut kept = kept_of(&mut self.run.app, self.found.take());
        for _ in 0..self.dice.below(4) {
            self.work();
        }
        let scope = places()[0].clone();
        loop {
            let store = std::mem::take(&mut self.run.store);
            (self.run, kept) = page(Left { store, kept }, &scope);
            if !self.dice.one_in(4) {
                break;
            }
            self.steps.push("and again".to_owned());
            kept = kept_of(&mut self.run.app, kept);
        }
        self.queue.clear();
        self.events.clear();
        self.told.clear();
        self.anew = false;
        self.found = kept;
        self.run.log_in();
        self.before.clone_from(&self.run.store.held);
        let left = self.run.app.offline_drafts.file_waits.iter();
        let below = left.filter(|(_, draft)| draft.below_stored);
        self.unsure.extend(below.map(|(scope, _)| scope.clone()));
        self.is_still_right();
    }

    fn step(&mut self) {
        let step = self.dice.below(14);
        let said = match step {
            0..3 => {
                let is_told = self.dice.one_in(3) || self.is_soon_told();
                self.types();
                format!("types, told: {is_told}")
            }
            3 if self.is_soon_told() => {
                self.deletes();
                "deletes".to_owned()
            }
            3 => "looks".to_owned(),
            4 => {
                self.run.app.save_idle_draft(Duration::ZERO);
                "a pause".to_owned()
            }
            5 | 6 => {
                self.work();
                "the worker works".to_owned()
            }
            7 | 8 => {
                self.hear();
                "the app hears".to_owned()
            }
            9 | 10 => {
                let at = self.dice.below(3);
                self.open(at);
                format!("opens {at}")
            }
            11 => {
                let is_told = self.dice.one_in(3) || self.is_soon_told();
                self.types_on();
                format!("types on, told: {is_told}")
            }
            12 => {
                self.begins_anew();
                "the session begins anew".to_owned()
            }
            _ => {
                self.reload();
                format!("a reload, with {:?} left", self.found)
            }
        };
        self.steps.push(said);
        // (As the page does after each piece of work.)
        if let Some(left) = self.run.app.take_what_still_waits() {
            self.found = left.into_iter().next();
        }
    }

    fn ends(mut self, seed: u64) {
        self.reload();
        for at in 0..3 {
            self.open(at);
            while self.work() | self.hear() {}
            self.run.app.after_a_pause();
            while self.work() | self.hear() {}
            let scope = &places()[at];
            self.is_right(scope, self.run.composer());
            assert_eq!(self.run.store.held(scope), self.run.composer(), "{seed}");
        }
        let left = self.run.app.take_what_still_waits();
        assert!(left.is_none_or(|left| left.is_empty()), "{seed}");
        assert!(kept_of(&mut self.run.app, None).is_none(), "{seed}");
    }
}

#[test]
fn a_draft_survives_pages_that_go_at_any_moment() {
    for seed in 0..400 {
        let mut pages = Pages::new(seed);
        for _ in 0..40 {
            pages.step();
        }
        pages.ends(seed);
    }
}
