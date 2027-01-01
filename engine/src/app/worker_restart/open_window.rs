//! A window that is open over a restart of the worker, or that is opened during one. Whatever it
//! has asked for and not got it asks for again by itself, or it says that it did not come, or
//! goes on from its last row. Else it loads for good, and nobody knows why.
//!
//! What a window asks for is found out by what is done in it: nothing but opening it, going to its
//! last row and Enter there, typing, or typing on where the answer to the first words is there
//! already. All of that is done three times: the worker stops before it has answered, it starts
//! anew instead and refuses, or it is just starting anew.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use super::super::held::Window;
use super::super::inventory::modal_variant;
use super::super::needs::Seat;
use super::super::samples;
use super::super::tests::type_text;
use super::NOT_CONNECTED;
use super::ways::{
    Way, actions, asked, clicks, meanwhile, pause, refused, restart, rows, told, windows,
};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixEvent, RESTARTING, RESTARTS};
use crate::shell::held_events::HeldEvents;
use crate::ui::rows_in_view::none;

/// What a window does not ask for again: its kind, how the question begins, and why.
const NOT_AGAIN: &[Left] = &[
    (
        "Settings",
        "AskQueued",
        "the question at Log out asks, and says until then that something may wait",
    ),
    (
        "RoomInfo",
        "AskQueued",
        "the question at Leave asks, and says until then that something may wait",
    ),
];

/// What a window says of what it asked for and did not get: its kind, how the question begins, and
/// the sentence, which stands in the window itself. It is no excuse for whatever else the window
/// asks.
const SAYS: &[Left] = &[
    (
        "Collect",
        "Collect(Unread",
        "The connection restarted before messages finished loading.",
    ),
    (
        "Collect",
        "Collect(Archive",
        "The connection restarted before the archive finished.",
    ),
    (
        "Details",
        "FetchSource",
        "The connection stopped before the source came",
    ),
    ("Details", "FetchSource", NOT_CONNECTED),
    (
        "Details",
        "FetchEditHistory",
        "The connection stopped before the edit history came",
    ),
    ("Details", "FetchEditHistory", NOT_CONNECTED),
];

type Left = (&'static str, &'static str, &'static str);

/// What is done in a window that is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Then {
    /// It was only opened.
    Nothing,
    /// To the last row, and Enter there: a list goes on.
    LastRow,
    /// The address of a person is typed, where a field has the keys.
    Typing,
    /// The first letters of a word were typed and what they find is there. Now the rest of them.
    TypingOn,
}

impl Then {
    fn does(self, way: &dyn Way, seat: &mut Seat) {
        match self {
            Self::Nothing => {
                way.go(seat);
            }
            Self::LastRow => {
                press(seat, KeyCode::End);
                press(seat, KeyCode::Enter);
            }
            Self::Typing => type_text(&mut seat.app, "@bob:example.org"),
            Self::TypingOn => type_text(&mut seat.app, "nch"),
        }
        pause(seat);
    }

    fn words(self) -> &'static str {
        match self {
            Self::Nothing => "as it is opened",
            Self::LastRow => "at Enter on its last row",
            Self::Typing => "for what was typed into it",
            Self::TypingOn => "for what was typed after the first words had found something",
        }
    }
}

fn press(seat: &mut Seat, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    seat.app.on_event(InputEvent::Key(key));
}

/// Every window that something opens, once for each page, each set of questions that it asks then,
/// and with and without a field that has the keys: how it is opened.
static OPENED: LazyLock<Vec<AnyWay>> = LazyLock::new(|| {
    let mut known: Vec<(Window, bool, BTreeSet<String>)> = Vec::new();
    let mut opened = Vec::new();
    for way in ways() {
        let mut seat = way.begin();
        if !way.go(&mut seat) {
            continue;
        }
        seat.app.on_tick();
        seat.seen();
        let first = asked(&mut seat);
        let Some(window) = seat.app.window_open().filter(|_| seat.app.modal.is_some()) else {
            continue;
        };
        // (Else it is a button of the window that asks, and `every_request` clicks it again.)
        let is_new = window.opened_from(way.stands_in());
        let types = seat.app.has_text_focus();
        let is_known = |(other, typed, questions): &(Window, bool, BTreeSet<String>)| {
            other.same_page(window) && *typed == types && *questions == first
        };
        if is_new && !known.iter().any(is_known) {
            known.push((window, types, first));
            opened.push(way);
        }
    }
    opened
});

fn ways() -> impl Iterator<Item = AnyWay> {
    let actions = actions().into_iter().map(any);
    let rows = rows().into_iter().map(any);
    let clicks = clicks().into_iter().map(any);
    actions.chain(rows).chain(clicks).chain(windows().map(any))
}

type AnyWay = Box<dyn Way + Send + Sync>;

fn any(way: impl Way + Send + Sync + 'static) -> AnyWay {
    Box::new(way)
}

/// The worker answers everything that it was asked, and every answer is good.
fn answered(seat: &mut Seat) {
    let commands = told(seat);
    for (name, make) in samples::EVENTS {
        if name.ends_with("Failed") || name.ends_with("Error") || name.starts_with("Not") {
            continue;
        }
        let made = make(&samples::Asked {
            app: &seat.app,
            commands: &commands,
        });
        for event in made {
            let ends = HeldEvents::is_session_boundary(&event)
                || matches!(event, MatrixEvent::WorkerCrashing | MatrixEvent::NewLogin);
            if !ends {
                seat.app.on_matrix(event);
            }
        }
    }
}

/// The window as it is before `then` is done. `None` where that cannot be done in it.
fn ready(way: &dyn Way, then: Then) -> Option<Seat> {
    let mut seat = way.begin();
    if then == Then::Nothing {
        return Some(seat);
    }
    way.go(&mut seat);
    seat.app.on_tick();
    let before = seat.app.window_open()?;
    answered(&mut seat);
    pause(&mut seat);
    if then == Then::TypingOn && seat.app.has_text_focus() {
        type_text(&mut seat.app, "lu");
        pause(&mut seat);
        answered(&mut seat);
        pause(&mut seat);
    }
    asked(&mut seat);
    let there = seat.app.window_open().is_some_and(|it| it == before);
    let types = matches!(then, Then::LastRow) || seat.app.has_text_focus();
    (there && types).then_some(seat)
}

/// What the open window did not ask for again, and does not own up to. Those of [`NOT_AGAIN`] and
/// [`SAYS`] go to `needed`.
fn forgotten(
    seat: &mut Seat,
    window: &str,
    first: &BTreeSet<String>,
    needed: &mut BTreeSet<Left>,
) -> Vec<String> {
    let second = asked(seat);
    let mut left = Vec::new();
    for question in first.difference(&second) {
        let named = |(kind, begin, _): &&Left| *kind == window && question.starts_with(begin);
        match NOT_AGAIN.iter().find(named) {
            Some(named) => drop(needed.insert(*named)),
            None => left.push(question.clone()),
        }
    }
    says(seat, window, &mut left, needed);
    if left.is_empty() {
        return left;
    }
    pause(seat);
    press(seat, KeyCode::End);
    press(seat, KeyCode::Enter);
    seat.app.on_tick();
    let offered = asked(seat);
    left.retain(|question| !offered.contains(question));
    // (Or that row turns to a page that says it, as the one with the source of a message does.)
    says(seat, window, &mut left, needed);
    left
}

/// Takes out of `left` those of which the open window says itself that the answer did not come.
fn says(seat: &mut Seat, window: &str, left: &mut Vec<String>, needed: &mut BTreeSet<Left>) {
    seat.seen();
    let shown = seat.window_text();
    left.retain(|question| {
        let mut named = SAYS.iter().filter(|(kind, begin, words)| {
            *kind == window && question.starts_with(begin) && shown.contains(words)
        });
        let first = named.next();
        needed.extend(first);
        first.is_none()
    });
}

/// What came of going through all windows.
struct Found {
    /// The questions that were asked, for the tests to see that there were some.
    all: BTreeSet<String>,
    /// What of [`NOT_AGAIN`] and [`SAYS`] is true.
    needed: BTreeSet<Left>,
    wrong: BTreeSet<String>,
}

impl Found {
    /// Each of them is gone through once, for two tests.
    fn of(then: Then) -> &'static Self {
        static AT_ONCE: LazyLock<Found> = LazyLock::new(|| every_window_asks_again(Then::Nothing));
        static LAST_ROW: LazyLock<Found> = LazyLock::new(|| every_window_asks_again(Then::LastRow));
        static TYPED: LazyLock<Found> = LazyLock::new(|| every_window_asks_again(Then::Typing));
        static ON: LazyLock<Found> = LazyLock::new(|| every_window_asks_again(Then::TypingOn));
        match then {
            Then::Nothing => &AT_ONCE,
            Then::LastRow => &LAST_ROW,
            Then::Typing => &TYPED,
            Then::TypingOn => &ON,
        }
    }

    /// Fails with what is wrong, or where fewer than `few` questions were asked.
    fn is_right(&self, few: usize) {
        none(&self.wrong.iter().cloned().collect::<Vec<_>>());
        assert!(self.all.len() > few, "{:#?}", self.all);
    }
}

/// Goes through all windows.
fn every_window_asks_again(then: Then) -> Found {
    let mut needed = BTreeSet::new();
    let mut wrong = BTreeSet::new();
    let mut refusals = BTreeSet::new();
    let mut all = BTreeSet::new();
    for way in &*OPENED {
        let way: &dyn Way = &**way;
        let Some(mut seat) = ready(way, then) else {
            continue;
        };
        then.does(way, &mut seat);
        let first = asked(&mut seat);
        let kind = |seat: &Seat| seat.app.modal.as_ref().map(modal_variant);
        let Some(window) = kind(&seat).filter(|_| !first.is_empty()) else {
            continue;
        };
        all.extend(first.iter().map(|question| format!("{window}: {question}")));
        restart(&mut seat);
        let mut look = |mut seat: Seat, when: &str| {
            if kind(&seat) != Some(window) {
                return;
            }
            // (Before anything is pressed that closes it.)
            seat.seen();
            let shown = seat.window_text();
            for question in forgotten(&mut seat, window, &first, &mut needed) {
                wrong.insert(format!(
                    "`Modal::{window}` asks for {question} {} (by {}). {when}, and once another \
                     worker is there the window has neither asked again nor said that it did not \
                     come, and its last row does not go on either. Ask again in \
                     `resume_after_restart` in engine/src/app/worker_restart.rs, and let go in \
                     `clear_in_flight_for_restart` there of what notes that it was asked. Ask only \
                     where `App::worker_live` says that somebody can answer. If the window says it, \
                     name the sentence in SAYS in engine/src/app/worker_restart/open_window.rs, and \
                     if it asks at another time, name that with the reason in NOT_AGAIN there. It \
                     shows: {shown}",
                    then.words(),
                    way.name()
                ));
            }
        };
        look(seat, "The worker stopped before it had answered");
        if let Some(mut seat) = ready(way, then) {
            then.does(way, &mut seat);
            let commands = told(&mut seat);
            refused(&mut seat, commands);
            let text = seat.window_text();
            let refusal = [RESTARTING, RESTARTS]
                .into_iter()
                .find(|it| text.contains(it));
            if then == Then::Nothing
                && let Some(refusal) = refusal
            {
                refusals.insert(format!(
                    "`Modal::{window}` still says \"{refusal}\" once the worker has a session \
                     again (opened by {}), although nobody has pressed a button in it. That is \
                     what the worker answers to a command that it refuses: name the event in \
                     `App::is_refusal` in engine/src/app/matrix_events.rs.",
                    way.name()
                ));
            }
            look(
                seat,
                "The worker began its session anew instead, and refused",
            );
        }
        if let Some(mut seat) = ready(way, then) {
            meanwhile(&mut seat, |seat| then.does(way, seat));
            look(seat, "The worker was just beginning its session anew");
        }
    }
    wrong.append(&mut refusals);
    Found { all, needed, wrong }
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_it_asked_as_it_opened() {
    let found = Found::of(Then::Nothing);
    found.is_right(20);
    for window in ["Sessions: Devices(Watch", "Keys: Devices(Watch"] {
        let seen = found.all.iter().any(|it| it.starts_with(window));
        assert!(seen, "{window}: {:#?}", found.all);
    }
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_its_last_row_asked() {
    Found::of(Then::LastRow).is_right(5);
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_was_typed_into_it() {
    Found::of(Then::Typing).is_right(2);
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_was_typed_after_an_answer() {
    Found::of(Then::TypingOn).is_right(2);
}

/// What is let through by name is looked at each time: a line that is not needed any more would
/// excuse the next one who forgets something.
#[test]
fn every_excuse_of_a_window_is_still_needed() {
    let ways = [Then::Nothing, Then::LastRow, Then::Typing, Then::TypingOn];
    let found = ways.map(Found::of);
    let is_needed = |named: &Left| found.iter().any(|found| found.needed.contains(named));
    let mut wrong = Vec::new();
    for (list, all) in [("NOT_AGAIN", NOT_AGAIN), ("SAYS", SAYS)] {
        for named in all.iter().filter(|named| !is_needed(named)) {
            wrong.push(format!(
                "take {named:?} out of {list} in engine/src/app/worker_restart/open_window.rs: \
                 `Modal::{}` asks again, or does not say that",
                named.0
            ));
        }
    }
    none(&wrong);
}
