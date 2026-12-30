//! A window that is open over a restart of the worker, or that is opened during one. Whatever it
//! has asked for and not got it asks for again by itself, or it says that it did not come, or
//! goes on from its last row. Else it loads for good, and nobody knows why.
//!
//! What a window asks for is found out by what is done in it: nothing but opening it, going to its
//! last row and Enter there, or typing. All of that is done twice: the worker stops before it has
//! answered, or it starts anew meanwhile and refuses.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use super::super::held::Window;
use super::super::inventory::modal_variant;
use super::super::needs::Seat;
use super::super::samples;
use super::super::tests::type_text;
use super::ways::{Way, actions, asked, clicks, meanwhile, pause, restart, rows, windows};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::MatrixEvent;
use crate::shell::held_events::HeldEvents;
use crate::ui::rows_in_view::none;

/// What a window does not ask for again: its kind, how the question begins, and why.
const NOT_AGAIN: &[Left] = &[(
    "Settings",
    "AskQueued",
    "the question at Log out asks, and says until then that something may wait",
)];

type Left = (&'static str, &'static str, &'static str);

/// How a window says that what it shows did not come, or not all of it.
const SAYS: [&str; 4] = [
    "connection stopped",
    "connection restarted",
    "Connection is restarting",
    "Not connected",
];

/// What is done in a window that is open.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    /// It was only opened.
    Nothing,
    /// To the last row, and Enter there: a list goes on.
    LastRow,
    /// The address of a person is typed, where a field has the keys.
    Typing,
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
        }
        pause(seat);
    }

    fn words(self) -> &'static str {
        match self {
            Self::Nothing => "as it is opened",
            Self::LastRow => "at Enter on its last row",
            Self::Typing => "for what was typed into it",
        }
    }
}

fn press(seat: &mut Seat, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    seat.app.on_event(InputEvent::Key(key));
}

/// Every window that something opens, once for each page and each set of questions that it asks
/// then: how it is opened.
static OPENED: LazyLock<Vec<AnyWay>> = LazyLock::new(|| {
    let mut known: Vec<(Window, BTreeSet<String>)> = Vec::new();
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
        let is_known = |(other, questions): &(Window, BTreeSet<String>)| {
            other.same_page(window) && *questions == first
        };
        if is_new && !known.iter().any(is_known) {
            known.push((window, first));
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
    let mut told = Vec::new();
    while let Ok(command) = seat.commands.try_recv() {
        told.push(command);
    }
    for (name, make) in samples::EVENTS {
        if name.ends_with("Failed") || name.ends_with("Error") || name.starts_with("Not") {
            continue;
        }
        let made = make(&samples::Asked {
            app: &seat.app,
            commands: &told,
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
    asked(&mut seat);
    let there = seat.app.window_open().is_some_and(|it| it == before);
    let types = then != Then::Typing || seat.app.has_text_focus();
    (there && types).then_some(seat)
}

/// What the open window did not ask for again, and does not own up to. Those of [`NOT_AGAIN`] go
/// to `needed`.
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
    if left.is_empty() || says(seat) {
        return Vec::new();
    }
    pause(seat);
    press(seat, KeyCode::End);
    press(seat, KeyCode::Enter);
    seat.app.on_tick();
    let offered = asked(seat);
    left.retain(|question| !offered.contains(question));
    // (Or that row turns to a page that says it, as the one with the source of a message does.)
    if says(seat) {
        left.clear();
    }
    left
}

/// Whether the screen says that something did not come.
fn says(seat: &mut Seat) -> bool {
    seat.seen();
    let shown = seat.text().replace(['"', '\n', '│', '┃', '║'], " ");
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    SAYS.iter().any(|words| shown.contains(words))
}

/// Goes through all windows. The questions that were asked, for the tests to see that there were
/// some, and what of [`NOT_AGAIN`] is true.
fn every_window_asks_again(then: Then) -> (BTreeSet<String>, BTreeSet<Left>) {
    let mut needed = BTreeSet::new();
    let mut wrong = BTreeSet::new();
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
            for question in forgotten(&mut seat, window, &first, &mut needed) {
                wrong.insert(format!(
                    "`Modal::{window}` asks for {question} {} (by {}). {when}, and once another \
                     worker is there the window has neither asked again nor said that it did not \
                     come, and its last row does not go on either. Ask again in \
                     `resume_after_restart` in engine/src/app/worker_restart.rs, and let go in \
                     `clear_in_flight_for_restart` there of what notes that it was asked. Ask only \
                     where `App::worker_live` says that somebody can answer. If the window asks at \
                     another time, name it with the reason in NOT_AGAIN in \
                     engine/src/app/worker_restart/open_window.rs",
                    then.words(),
                    way.name()
                ));
            }
        };
        look(seat, "The worker stopped before it had answered");
        let Some(mut seat) = ready(way, then) else {
            continue;
        };
        meanwhile(&mut seat, |seat| then.does(way, seat));
        look(seat, "The worker was just starting anew and refused");
    }
    none(&wrong.into_iter().collect::<Vec<_>>());
    (all, needed)
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_it_asked_as_it_opened() {
    let (all, needed) = every_window_asks_again(Then::Nothing);
    assert!(all.len() > 20, "{all:#?}");
    for window in ["Sessions: Devices(Watch", "Keys: Devices(Watch"] {
        let seen = all.iter().any(|it| it.starts_with(window));
        assert!(seen, "{window}: {all:#?}");
    }
    for named in NOT_AGAIN {
        assert!(
            needed.contains(named),
            "take {:?} out of NOT_AGAIN in engine/src/app/worker_restart/open_window.rs: \
             `Modal::{}` asks again",
            named.1,
            named.0
        );
    }
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_its_last_row_asked() {
    let (all, _) = every_window_asks_again(Then::LastRow);
    assert!(all.len() > 5, "{all:#?}");
}

#[test]
fn a_window_asks_again_after_a_restart_for_what_was_typed_into_it() {
    let (all, _) = every_window_asks_again(Then::Typing);
    assert!(all.len() > 2, "{all:#?}");
}
