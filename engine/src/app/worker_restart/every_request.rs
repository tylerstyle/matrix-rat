//! The worker stops before it has answered, and another one takes its place. Whatever the app
//! asks the worker for is asked here in this way: by every action, and by every button of every
//! window. After the restart the same can be asked again, and a window that is still open has
//! asked again by itself.

use std::collections::BTreeSet;

use super::super::held::Window;
use super::super::inventory::{Fixture, extra_sweep_fixtures, fixtures, modal_variant};
use super::super::needs::{self, SELECTED, SITUATIONS, Seat};
use super::super::samples::ME;
use crate::action::table::{ACTIONS, About, ActionSpec};
use crate::action::{Action, Pane};
use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{MatrixEvent, MatrixHandle, SyncStatus};
use crate::ui::hit::HitId;
use crate::ui::rows_in_view::none;
use crate::verify::GUARD;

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

/// What a window has asked as it opened, and does not ask again: the kind of the window, how the
/// question begins, and why.
const NOT_AGAIN: &[(&str, &str, &str)] = &[
    (
        "Details",
        "FetchSource(",
        "the window says that the connection stopped",
    ),
    (
        "Collect",
        "Collect(Unread(",
        "the window says that the connection restarted",
    ),
    ("Threads", "ListThreads(", "its last row offers to go on"),
    (
        "Settings",
        "AskQueued",
        "the question at Log out asks, and says until then that something may wait",
    ),
    (
        "Gallery",
        "Collect(Gallery(",
        "its last row offers to go on",
    ),
];

/// News that nobody waits to have answered. And previews of links, which are asked for once more
/// where no answer has come after a while.
const NO_ANSWER: [&str; 5] = [
    "Typing(",
    "SaveDraft(",
    "LinkPreview",
    "Manage(StopInfo",
    "Devices(KeyConfirmed",
];

/// What the worker was asked since the last call, by the kinds of the commands: without the
/// numbers, which differ each time, and without what a switch was set to, which is the other one
/// of the two each time.
fn asked(seat: &mut Seat) -> BTreeSet<String> {
    let mut kinds = BTreeSet::new();
    while let Ok(command) = seat.commands.try_recv() {
        let shown = format!("{command:?}");
        if NO_ANSWER.iter().any(|news| shown.starts_with(news)) {
            continue;
        }
        let shown = shown.replace("true", "").replace("false", "");
        kinds.insert(shown.chars().filter(|it| !it.is_ascii_digit()).collect());
    }
    kinds
}

/// The worker crashes, and another one takes its place and has logged in.
pub(super) fn restart(seat: &mut Seat) {
    seat.app.on_worker_crashed(true);
    another_worker(seat);
}

/// Another worker takes the place of the one that is gone, and has logged in.
pub(super) fn another_worker(seat: &mut Seat) {
    let (handle, commands) = MatrixHandle::for_test();
    seat.commands = commands;
    seat.app.attach_worker(handle);
    seat.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    seat.app.on_matrix(needs::rooms());
    seat.app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
    seat.app.on_matrix(MatrixEvent::CaughtUp);
    if seat.app.room_id().is_some() {
        seat.say(needs::messages());
    }
    seat.app.on_tick();
    seat.app.toast = None;
    seat.seen();
}

/// Something that asks the worker, and can be done again: an action, or a click in a window.
trait Way {
    fn name(&self) -> String;
    /// Before it is done.
    fn begin(&self) -> Seat;
    /// The window in which it is done.
    fn stands_in(&self) -> Option<Window>;
    /// Whether it could be done.
    fn go(&self, seat: &mut Seat) -> bool;
}

struct Does {
    spec: &'static ActionSpec,
    situation: &'static str,
    set_up: fn(&mut Seat),
    selected: Option<usize>,
}

impl Does {
    fn select(&self, seat: &mut Seat) {
        if self.selected.is_some() {
            seat.app.set_focus(Pane::Timeline);
            seat.app.timeline.selected = self.selected;
        }
    }
}

impl Way for Does {
    fn name(&self) -> String {
        format!("`{}` ({})", self.spec.name, self.situation)
    }

    fn begin(&self) -> Seat {
        let mut seat = Seat::new();
        (self.set_up)(&mut seat);
        self.select(&mut seat);
        seat.seen();
        asked(&mut seat);
        seat
    }

    fn stands_in(&self) -> Option<Window> {
        None
    }

    fn go(&self, seat: &mut Seat) -> bool {
        seat.clock.pass(GUARD * 2);
        self.select(seat);
        seat.app.modal = None;
        seat.app.carry_out(self.spec.action);
        true
    }
}

struct Clicks {
    window: Fixture,
    page: Option<Window>,
    target: HitId,
}

impl Clicks {
    fn open(window: &Fixture) -> Seat {
        let mut seat = Seat::new();
        (window.setup)(&mut seat.app);
        seat.seen();
        asked(&mut seat);
        seat
    }

    fn click(&self, seat: &mut Seat) -> bool {
        seat.seen();
        seat.clock.pass(GUARD * 2);
        seat.app.clicks_apart();
        let Some((column, row)) = uncovered(seat, self.target) else {
            return false;
        };
        seat.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        true
    }
}

impl Way for Clicks {
    fn name(&self) -> String {
        format!("{:?} in the window `{}`", self.target, self.window.name)
    }

    fn begin(&self) -> Seat {
        Self::open(&self.window)
    }

    fn stands_in(&self) -> Option<Window> {
        self.page
    }

    fn go(&self, seat: &mut Seat) -> bool {
        // (A click before may have opened another one.)
        let there = same_page(seat.app.window_open(), self.page) && self.click(seat);
        if there && seat.app.question().is_some() {
            self.click(seat);
        }
        there
    }
}

fn same_page(one: Option<Window>, other: Option<Window>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => one.same_page(other),
        (one, other) => one.is_none() && other.is_none(),
    }
}

/// Where this can be clicked: not behind something else.
fn uncovered(seat: &Seat, target: HitId) -> Option<(u16, u16)> {
    let hits = &seat.app.hits;
    let at = hits.last_rect_of(target)?;
    let middle = (at.x + at.width / 2, at.y + at.height / 2);
    (hits.at(middle.0, middle.1) == Some(target)).then_some(middle)
}

fn actions() -> Vec<Does> {
    let mut all = Vec::new();
    for spec in ACTIONS {
        let selected: Vec<Option<usize>> = match spec.action.facts().about {
            About::App | About::Chat => vec![None],
            About::Message => (0..SELECTED).map(Some).collect(),
        };
        for (situation, set_up) in SITUATIONS {
            for selected in selected.iter().copied() {
                all.push(Does {
                    spec,
                    situation,
                    set_up: *set_up,
                    selected,
                });
            }
        }
    }
    all
}

fn clicks() -> Vec<Clicks> {
    let mut all = Vec::new();
    for number in 0..fixtures().len() + extra_sweep_fixtures().len() {
        let window = || {
            let mut windows = fixtures().into_iter().chain(extra_sweep_fixtures());
            windows.nth(number).unwrap()
        };
        let seat = Clicks::open(&window());
        let mut targets: Vec<HitId> = Vec::new();
        for (_, target) in seat.app.hits.entries() {
            if !targets.contains(target) && uncovered(&seat, *target).is_some() {
                targets.push(*target);
            }
        }
        let page = seat.app.window_open();
        all.extend(targets.into_iter().map(|target| Clicks {
            window: window(),
            page,
            target,
        }));
    }
    all
}

/// The worker stops as it is asked. What is the next one asked for, by the app itself and then as
/// the same is done again? First without having been asked before the restart. `None` where the
/// same cannot be done again.
fn again(way: &impl Way) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    let mut only = way.begin();
    restart(&mut only);
    asked(&mut only);
    way.go(&mut only).then_some(())?;
    let mut twice = way.begin();
    way.go(&mut twice);
    restart(&mut twice);
    way.go(&mut twice).then_some(())?;
    Some((asked(&mut only), asked(&mut twice)))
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
        if let Some((should, does)) = again(&way)
            && !should.is_subset(&does)
        {
            if DONE.iter().any(|(action, _)| *action == way.spec.action) {
                needed.push(way.spec.action);
            } else {
                wrong.push(stays(&way.name(), &should, &does));
            }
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
        if let Some((should, does)) = again(&way)
            && !should.is_subset(&does)
        {
            wrong.push(stays(&way.name(), &should, &does));
        }
    }
    assert!(looked_at > 40, "{looked_at}");
    none(&wrong);
}

fn stays(way: &str, should: &BTreeSet<String>, does: &BTreeSet<String>) -> String {
    format!(
        "{way} asked the worker, which stopped before it had answered. Done once more after the \
         restart it was asked for {does:?}, and for {should:?} where that was the first time: \
         the app still waits for the first answer. Let go of that in `clear_in_flight_for_restart` in \
         engine/src/app/worker_restart.rs. If what it did holds over a restart, name it with the \
         reason in DONE in engine/src/app/worker_restart/every_request.rs"
    )
}

#[test]
fn a_window_that_stays_open_over_a_restart_asks_again() {
    let mut wrong = BTreeSet::new();
    let mut opened = BTreeSet::new();
    let mut needed = BTreeSet::new();
    let mut look = |way: &dyn Way| {
        let mut seat = way.begin();
        if !way.go(&mut seat) {
            return;
        }
        seat.app.on_tick();
        seat.seen();
        let first = asked(&mut seat);
        let Some(window) = seat.app.modal.as_ref().map(modal_variant) else {
            return;
        };
        // (Else it is a button of the window that asks, and can be clicked again.)
        let window_open = seat.app.window_open();
        let has_opened = window_open.is_some_and(|open| open.opened_from(way.stands_in()));
        if !has_opened || first.is_empty() || !opened.insert((window, first.clone())) {
            return;
        }
        restart(&mut seat);
        if seat.app.modal.as_ref().map(modal_variant) != Some(window) {
            return;
        }
        let second = asked(&mut seat);
        for question in first.difference(&second) {
            let named = |(kind, begin, _): &&(&str, &str, &str)| {
                *kind == window && question.starts_with(begin)
            };
            if let Some(named) = NOT_AGAIN.iter().find(named) {
                needed.insert(named);
                continue;
            }
            wrong.insert(format!(
                "`Modal::{window}` asks for {question} as it is opened by {}, and not again after \
                 a restart of the worker, whose answer never comes. Ask again in \
                 `resume_after_restart` in engine/src/app/worker_restart.rs. If the window says \
                 itself that there is no answer, or asks at another time, name it with the reason \
                 in NOT_AGAIN in engine/src/app/worker_restart/every_request.rs",
                way.name()
            ));
        }
    };
    for way in actions() {
        look(&way);
    }
    for way in clicks() {
        look(&way);
    }
    for named in NOT_AGAIN {
        if !needed.contains(named) {
            wrong.insert(format!(
                "take {:?} out of NOT_AGAIN in engine/src/app/worker_restart/every_request.rs: \
                 `Modal::{}` asks again",
                named.1, named.0
            ));
        }
    }
    none(&wrong.into_iter().collect::<Vec<_>>());
}
