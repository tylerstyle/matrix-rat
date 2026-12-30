//! The worker stops before it has answered, or it starts anew and refuses what it was asked before
//! or is asked meanwhile. Then there is one with a session again. Whatever the app asks the worker
//! for is asked here in this way: by every action, by every row of the palette, and by every button
//! of every window. After the restart the same can be asked again. What a window that is open asks
//! by itself is in `open_window.rs`.

use std::collections::BTreeSet;

use super::super::needs::Seat;
use super::ways::{Way, actions, asked, clicks, meanwhile, refused, restart, rows, told};
use crate::action::Action;
use crate::ui::rows_in_view::none;

/// Done once more they ask for nothing, and that is right.
const DONE: &[(Action, &str)] = &[
    (Action::Back, "the chat is closed"),
    (Action::CloseChat, "the chat is closed"),
    (Action::DeclineCall, "the call rings here no more"),
    (
        Action::TranscribeAgain,
        "the message says that it failed, and `transcribe` does it",
    ),
];

type Stops = fn(&dyn Way, &mut Seat);

/// When the worker stops, and what becomes of the question.
const STOPS: [(&str, Stops); 3] = [
    ("which stopped before it had answered", |way, seat| {
        way.go(seat);
        restart(seat);
    }),
    ("which began anew instead, and refused", |way, seat| {
        way.go(seat);
        let commands = told(seat);
        refused(seat, commands);
    }),
    ("which was just beginning anew", |way, seat| {
        meanwhile(seat, |seat| way.go(seat));
    }),
];

/// What a switch was set to is left out: it is the other one of the two each time.
fn without_switches(asked: BTreeSet<String>) -> BTreeSet<String> {
    let without = |kind: String| kind.replace("true", "").replace("false", "");
    asked.into_iter().map(without).collect()
}

/// The worker is asked for something and `stops`. What is the next one asked for, by the app
/// itself and then as the same is done again? First without having been asked before the restart.
/// `None` where the same cannot be done again.
fn again(way: &dyn Way, stops: Stops) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    let mut only = way.begin();
    restart(&mut only);
    asked(&mut only);
    way.go(&mut only).then_some(())?;
    let mut twice = way.begin();
    stops(way, &mut twice);
    way.go(&mut twice).then_some(())?;
    let [should, does] = [only, twice].map(|mut seat| without_switches(asked(&mut seat)));
    Some((should, does))
}

/// How the same cannot be asked again, or nothing.
fn stays(way: &dyn Way) -> Vec<String> {
    let mut wrong = Vec::new();
    for (what, stops) in STOPS {
        if let Some((should, does)) = again(way, stops)
            && !should.is_subset(&does)
        {
            wrong.push(format!(
                "{} asked the worker, {what}. Done once more after the restart it was asked for \
                 {does:?}, and for {should:?} where that was the first time: the app still waits \
                 for the first answer. Let go of that in `clear_in_flight_for_restart` in \
                 engine/src/app/worker_restart.rs, and ask only where `worker_live` says that \
                 somebody can answer. If what it did holds over a restart, name it with the \
                 reason in DONE in engine/src/app/worker_restart/every_request.rs",
                way.name()
            ));
        }
    }
    wrong
}

#[test]
fn what_was_asked_before_a_restart_can_be_asked_after_it() {
    let mut wrong = Vec::new();
    let mut known = BTreeSet::new();
    let mut needed = Vec::new();
    for way in actions() {
        let mut seat = way.begin();
        way.go(&mut seat);
        let first = asked(&mut seat);
        if first.is_empty() || !known.insert((way.spec.name, first)) {
            continue;
        }
        let stays = stays(&way);
        if DONE.iter().any(|(action, _)| *action == way.spec.action) {
            needed.extend((!stays.is_empty()).then_some(way.spec.action));
        } else {
            wrong.extend(stays);
        }
    }
    for (action, _) in DONE {
        if !needed.contains(action) {
            wrong.push(format!(
                "take {action:?} out of DONE in \
                 engine/src/app/worker_restart/every_request.rs: it can be asked again"
            ));
        }
    }
    assert!(known.len() > 40, "{}", known.len());
    none(&wrong);
}

#[test]
fn what_a_row_of_the_palette_asked_before_a_restart_can_be_asked_after_it() {
    let mut wrong = Vec::new();
    let mut looked_at = 0;
    for way in rows() {
        let mut seat = way.begin();
        way.go(&mut seat);
        if !asked(&mut seat).is_empty() {
            looked_at += 1;
            wrong.extend(stays(&way));
        }
    }
    assert!(looked_at > 5, "{looked_at}");
    none(&wrong);
}

#[test]
fn what_a_window_asked_before_a_restart_can_be_asked_after_it() {
    let mut wrong = Vec::new();
    let mut looked_at = 0;
    for way in clicks() {
        let mut seat = way.begin();
        way.go(&mut seat);
        if asked(&mut seat).is_empty() {
            continue;
        }
        looked_at += 1;
        wrong.extend(stays(&way));
    }
    assert!(looked_at > 40, "{looked_at}");
    none(&wrong);
}
