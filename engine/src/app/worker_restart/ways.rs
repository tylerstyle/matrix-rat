//! What the tests of a restart do: whatever asks the worker for something, by an action, by a row
//! of the palette, by a button of a window or as a window opens. And how the worker stops: before
//! it has answered, or before it is asked, and whether it refuses then what it was asked.

use std::collections::BTreeSet;

use super::super::held::Window;
use super::super::inventory::{Fixture, extra_sweep_fixtures, fixtures};
use super::super::needs::{self, SELECTED, SITUATIONS, Seat};
use super::super::samples::{self, ME};
use crate::action::table::{ACTIONS, About, ActionSpec, action_spec};
use crate::action::{Action, Pane};
use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixHandle, SyncStatus, matrix_event_channel,
    refuse_command_during_restart,
};
use crate::modal::Modal;
use crate::palette::Target;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// What needs no second try after a restart: news to which there is no answer, a draft, which the
/// app keeps until it is stored, and previews of links, which are asked for once more where no
/// answer has come after a while.
const NO_ANSWER: [&str; 5] = [
    "Typing(",
    "SaveDraft(",
    "LinkPreview",
    "Manage(StopInfo",
    "Devices(KeyConfirmed",
];

/// What the worker was told since the last call.
pub(super) fn told(seat: &mut Seat) -> Vec<MatrixCmd> {
    std::iter::from_fn(|| seat.commands.try_recv().ok()).collect()
}

/// What the worker was asked since the last call, by the kinds of the commands: without the
/// numbers, which differ each time.
pub(super) fn asked(seat: &mut Seat) -> BTreeSet<String> {
    let commands = told(seat).into_iter();
    commands
        .map(|command| format!("{command:?}"))
        .filter(|shown| !NO_ANSWER.iter().any(|news| shown.starts_with(news)))
        .map(|shown| shown.chars().filter(|it| !it.is_ascii_digit()).collect())
        .collect()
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
    logged_in(seat);
}

/// Something is done while the worker begins its session anew. It refuses all that it is asked,
/// at once and in its own words, and then it has logged in.
pub(super) fn meanwhile<T>(seat: &mut Seat, does: impl FnOnce(&mut Seat) -> T) -> T {
    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    let done = does(seat);
    refuse(seat, Vec::new());
    logged_in(seat);
    done
}

/// The worker had `commands` before it, and answers none of them: it begins its session anew,
/// refuses them as it says so, and then it has logged in.
pub(super) fn refused(seat: &mut Seat, commands: Vec<MatrixCmd>) {
    seat.app.on_matrix(MatrixEvent::SessionRestarting);
    refuse(seat, commands);
    logged_in(seat);
}

/// The worker refuses `commands`, and what it was told since.
pub(super) fn refuse(seat: &mut Seat, commands: Vec<MatrixCmd>) {
    let (events, mut refusals) = matrix_event_channel();
    for command in commands.into_iter().chain(told(seat)) {
        refuse_command_during_restart(command, &events);
    }
    while let Ok(event) = refusals.try_recv() {
        seat.app.on_matrix(event);
    }
}

/// Time passes in which nothing is done: a search begins, and a question can be answered.
pub(super) fn pause(seat: &mut Seat) {
    seat.clock.pass(GUARD * 2);
    seat.app.tick_user_search();
    seat.app.tick_dir_search();
    seat.app.on_tick();
    seat.seen();
}

/// The lists that are watched, and how the command begins that watches each: whoever watches one
/// is told at once what is in it.
const WATCHED: [(&str, &str); 3] = [
    ("Identity(Changed)", "Identity(Watch(Some"),
    ("Devices(List)", "Devices(Watch(Some"),
    ("Keywords(List)", "Keywords(Watch(Some"),
];

fn watched_lists_come(seat: &mut Seat) {
    let commands = told(seat);
    let watches = |watch: &str| {
        let mut shown = commands.iter().map(|command| format!("{command:?}"));
        shown.any(|command| command.starts_with(watch))
    };
    let watched = WATCHED.iter().filter(|(_, watch)| watches(watch));
    let watched: Vec<&str> = watched.map(|(list, _)| *list).collect();
    let lists: Vec<MatrixEvent> = samples::EVENTS
        .iter()
        .filter(|(name, _)| watched.iter().any(|list| list.starts_with(name)))
        .flat_map(|(_, make)| {
            make(&samples::Asked {
                app: &seat.app,
                commands: &commands,
            })
        })
        .filter(|event| watched.contains(&samples::whole_kind_of(event).as_str()))
        .collect();
    // They were only looked at: the test still wants to know what was asked.
    for command in commands {
        seat.app.send_matrix(command);
    }
    for list in lists {
        seat.app.on_matrix(list);
    }
}

/// The worker has a session, and tells of it what it tells every time.
pub(super) fn logged_in(seat: &mut Seat) {
    seat.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    watched_lists_come(seat);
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
pub(super) trait Way {
    fn name(&self) -> String;
    /// Before it is done.
    fn begin(&self) -> Seat;
    /// The window in which it is done, if there is one.
    fn stands_in(&self) -> Option<Window>;
    /// Whether it could be done.
    fn go(&self, seat: &mut Seat) -> bool;
}

pub(super) struct Does {
    pub(super) spec: &'static ActionSpec,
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

/// A row of the palette that does what no key can be bound to: a setting, the window of the keys,
/// what is done with the open room.
pub(super) struct Row {
    action: Action,
    title: String,
    set_up: fn(&mut Seat),
}

impl Row {
    /// Opens the palette, and tells which rows can be chosen: where each is, what it does and
    /// what it is called.
    fn all(seat: &mut Seat) -> Vec<(usize, Action, String)> {
        seat.app.modal = None;
        seat.app.open_palette();
        let Some(Modal::Palette(palette)) = &seat.app.modal else {
            return Vec::new();
        };
        let entries =
            (0..palette.filtered.len()).filter_map(|at| Some((at, palette.entry_at(at)?)));
        let enabled = entries.filter(|(_, entry)| entry.enabled);
        let rows = enabled.filter_map(|(at, entry)| match &entry.target {
            Target::Action(action) => Some((at, *action, entry.title.clone())),
            Target::Room(_) | Target::Space(_) | Target::Theme(_) => None,
        });
        rows.collect()
    }
}

impl Way for Row {
    fn name(&self) -> String {
        format!("\"{}\" in the palette", self.title)
    }

    fn begin(&self) -> Seat {
        let mut seat = Seat::new();
        (self.set_up)(&mut seat);
        seat.seen();
        asked(&mut seat);
        seat
    }

    fn stands_in(&self) -> Option<Window> {
        None
    }

    fn go(&self, seat: &mut Seat) -> bool {
        seat.clock.pass(GUARD * 2);
        let rows = Self::all(seat);
        let Some((at, ..)) = rows.iter().find(|(_, action, _)| *action == self.action) else {
            seat.app.modal = None;
            return false;
        };
        seat.app.run_palette_at(*at);
        true
    }
}

/// Each of them where it can first be chosen.
pub(super) fn rows() -> Vec<Row> {
    let mut all: Vec<Row> = Vec::new();
    for (_, set_up) in SITUATIONS {
        let mut seat = Seat::new();
        set_up(&mut seat);
        seat.seen();
        for (_, action, title) in Row::all(&mut seat) {
            if action_spec(action).is_none() && !all.iter().any(|row| row.action == action) {
                all.push(Row {
                    action,
                    title,
                    set_up: *set_up,
                });
            }
        }
    }
    all
}

pub(super) struct Clicks {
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

/// A window as the inventory opens it.
pub(super) struct Opens(Fixture);

impl Way for Opens {
    fn name(&self) -> String {
        format!("the inventory, as `{}`", self.0.name)
    }

    fn begin(&self) -> Seat {
        let mut seat = Seat::new();
        seat.seen();
        asked(&mut seat);
        seat
    }

    fn stands_in(&self) -> Option<Window> {
        None
    }

    fn go(&self, seat: &mut Seat) -> bool {
        (self.0.setup)(&mut seat.app);
        true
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

pub(super) fn actions() -> Vec<Does> {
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

pub(super) fn clicks() -> Vec<Clicks> {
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

pub(super) fn windows() -> impl Iterator<Item = Opens> {
    fixtures()
        .into_iter()
        .chain(extra_sweep_fixtures())
        .map(Opens)
}
