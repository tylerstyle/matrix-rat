//! The runs: each fills an app with one thing ([`Filling`]), ends its session one way or the other,
//! and compares it with a new one, at the login screen and after the next login.
//!
//! They are many, so they are divided into three parts, which the tests ask for ([`Report::of`]):
//! the steps in an app of the terminal, those in one of the browser, and the random runs. Each part
//! is run once, whoever asks first.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::OnceLock;

use super::Look;
use super::begun::BEGUN;
use super::look::Fields;
use super::stage::{End, STEP, Stage};
use crate::action::Action;
use crate::app::inventory::{Fixture, extra_sweep_fixtures, fixtures};
use crate::app::{random, samples};
use crate::complete::COMMANDS;
use crate::input::KeyCode;
use crate::keymap::ACTIONS;
use crate::matrix::MatrixEvent;
use crate::platform::Platform;
use crate::saved::LoadProblem;
use crate::storage::MemStorage;
use crate::time::given::GivenClock;

/// Who logs in after the account of the samples.
const NEXT: &str = "@carol:example.net";

const ENDS: [End; 2] = [End::Logout, End::ByTheServer];

/// What the app is filled with.
#[derive(Clone, Copy)]
enum Filling {
    /// A window, by its place in the inventory; `true`: and what the worker answers.
    Window(usize, bool),
    /// An action by its place in the key bindings; the same.
    Action(usize, bool),
    /// An event by its place in the samples.
    Event(usize),
    /// A command written in the composer, by its place among them.
    Command(usize),
    /// Something that was begun, by its place in [`BEGUN`].
    Begun(usize, bool),
    /// A run of `app::random`.
    Random(u64),
}

/// How one run went.
struct Outcome {
    /// What was filled: the fields a leftover of which would be seen.
    filled: Look,
    /// What was left at the login screen, and after somebody else had logged in.
    left: Look,
    left_after_login: Look,
}

/// The windows of the inventory.
fn windows() -> Vec<Fixture> {
    fixtures()
        .into_iter()
        .chain(extra_sweep_fixtures())
        .collect()
}

/// Everything the app is filled with in `part`, with its name.
fn fillings(part: Part) -> Vec<(String, Filling)> {
    let Part::Steps(platform) = part else {
        return (0..RUNS)
            .map(|number| (format!("run {number}"), Filling::Random(number)))
            .collect();
    };
    let mut all = Vec::new();
    let mut both = |name: String, filling: fn(usize, bool) -> Filling, at: usize| {
        all.push((name.clone(), filling(at, false)));
        all.push((format!("{name}, answers"), filling(at, true)));
    };
    for (at, window) in windows().iter().enumerate() {
        both(format!("window {}", window.name), Filling::Window, at);
    }
    for (at, spec) in ACTIONS.iter().enumerate() {
        if !matches!(spec.action, Action::Quit | Action::Suspend) {
            both(format!("action {}", spec.name), Filling::Action, at);
        }
    }
    for (at, (name, on, _)) in BEGUN.iter().enumerate() {
        if on.contains(&platform) {
            both(format!("begun: {name}"), Filling::Begun, at);
        }
    }
    for (at, (name, _)) in samples::EVENTS.iter().enumerate() {
        all.push((format!("event {name}"), Filling::Event(at)));
    }
    for (at, (name, _)) in COMMANDS.iter().enumerate() {
        all.push((format!("command {name}"), Filling::Command(at)));
    }
    all
}

const RUNS: u64 = 200;

/// Fills an app, ends its session and compares it; `None` where the session cannot end so.
fn run(filling: Filling, end: End, platform: Platform) -> Option<Outcome> {
    let (clock, mut old, mut new) = match filling {
        Filling::Random(number) => {
            // The same app, to which nothing happened. Its clock ends before the other's begins.
            let (clock, new, new_worker) = random::played(number, false)?;
            drop(clock);
            let (clock, old, old_worker) = random::played(number, true)?;
            let clock = Rc::new(clock);
            let of = |app, worker| Stage::of(app, worker, MemStorage::default(), &clock);
            let (old, new) = (of(old, old_worker), of(new, new_worker));
            (clock, old, new)
        }
        _ => {
            let clock = Rc::new(GivenClock::start());
            let (old, new) = (
                Stage::start(platform, &clock),
                Stage::start(platform, &clock),
            );
            (clock, old, new)
        }
    };
    if !matches!(filling, Filling::Random(_)) {
        clock.pass(STEP);
        old.log_in(samples::ME, samples::ROOM);
        clock.pass(STEP);
    }
    // Where no answers come, the shell has not taken either what it is asked last.
    old.shell_is_busy = match filling {
        Filling::Window(_, answered)
        | Filling::Action(_, answered)
        | Filling::Begun(_, answered) => !answered,
        Filling::Event(_) | Filling::Command(_) => true,
        Filling::Random(_) => false,
    };
    match filling {
        Filling::Window(at, answered) => {
            (windows()[at].setup)(&mut old.app);
            old.draw();
            if answered {
                old.answers();
            } else {
                // Into its field, where it has one.
                old.press(KeyCode::Char('a'));
                old.draw();
            }
        }
        Filling::Action(at, answered) => {
            // About every message there is; what it opens for the last one stays open. An odd
            // number of times: a switch does not end as it began.
            for message in (0..samples::messages().len()).chain([0]) {
                old.app.modal = None;
                old.app.timeline.selected = Some(message);
                old.app.perform(ACTIONS[at].action);
                old.draw();
            }
            if answered {
                old.answers();
            }
        }
        Filling::Event(at) => {
            old.samples(samples::EVENTS[at].1);
            old.draw();
        }
        Filling::Command(at) => {
            let command = COMMANDS[at].0;
            old.app
                .composer
                .set_text(&format!("{command} 2026-01-02 cat.png"));
            old.app.perform(Action::Send);
            old.draw();
        }
        Filling::Begun(at, answered) => {
            BEGUN[at].2(&mut old);
            if answered {
                old.draw();
                old.answers();
            }
        }
        Filling::Random(_) => {}
    }
    let mut filled = Look::default();
    old.app.look(&new.app, &mut filled);
    clock.pass(STEP);
    new.shell_is_busy = old.shell_is_busy;
    if !old.end(end) {
        return None;
    }
    new.hear(MatrixEvent::NeedLogin { reason: None });
    let mut left = Look::default();
    old.app.look(&new.app, &mut left);
    // Once more with the login screen drawn.
    old.draw();
    new.draw();
    old.app.look(&new.app, &mut left);
    old.kept_as_in(&new, &mut left);
    clock.pass(STEP);
    for stage in [&mut old, &mut new] {
        stage.shell_is_busy = false;
        stage.turn();
        stage.told.clear();
        stage.log_in(NEXT, "!next:example.net");
    }
    // The list of saved messages that the server's end left in the storage is another
    // account's: whoever logs in is told that, and no more.
    if left.differ.contains_key("storage: saved") {
        let told = LoadProblem::OtherAccount { kept: true }.message();
        let toast = old.app.toast.take();
        assert!(
            toast.is_some_and(|(toast, _)| toast == told),
            "the next account is told nothing, or something else"
        );
    }
    let mut left_after_login = Look::default();
    old.app.look(&new.app, &mut left_after_login);
    old.kept_as_in(&new, &mut left_after_login);
    Some(Outcome {
        filled,
        left,
        left_after_login,
    })
}

/// What one of the tests below looks at: they run beside each other.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// Every filling but the random runs, in an app of this kind.
    Steps(Platform),
    Random,
}

const PARTS: [Part; 3] = [
    Part::Steps(Platform::Terminal),
    Part::Steps(Platform::Browser),
    Part::Random,
];

pub(super) const TERMINAL_PART: usize = 0;
pub(super) const BROWSER_PART: usize = 1;
pub(super) const RANDOM_PART: usize = 2;

/// Where a field differed: at which end, and whether somebody else had logged in since.
type Place = (End, bool);

/// What the runs of a part found.
#[derive(Default)]
pub(super) struct Report {
    /// By field: its type, and which fillings left it where.
    pub(super) left: BTreeMap<String, (&'static str, BTreeMap<Place, Vec<String>>)>,
    /// The fields that were filled just before an end.
    pub(super) filled: BTreeSet<String>,
    /// As in [`Look`].
    pub(super) by_debug: BTreeSet<String>,
    pub(super) all: BTreeSet<String>,
    /// How often a session was ended, and after what it could not end so.
    pub(super) ended: usize,
    pub(super) not_ended: Vec<String>,
}

impl Report {
    fn add(&mut self, other: Self) {
        for (path, (of, places)) in other.left {
            let (_, by) = self
                .left
                .entry(path)
                .or_insert_with(|| (of, BTreeMap::new()));
            for (place, names) in places {
                by.entry(place).or_default().extend(names);
            }
        }
        self.filled.extend(other.filled);
        self.by_debug.extend(other.by_debug);
        self.all.extend(other.all);
        self.ended += other.ended;
        self.not_ended.extend(other.not_ended);
    }

    fn run(&mut self, name: &str, end: End, outcome: Outcome) {
        self.ended += 1;
        self.filled.extend(outcome.filled.differ.into_keys());
        for (later, look) in [(false, outcome.left), (true, outcome.left_after_login)] {
            for (path, of) in look.differ {
                let (_, by) = self
                    .left
                    .entry(path)
                    .or_insert_with(|| (of, BTreeMap::new()));
                by.entry((end, later)).or_default().push(name.to_owned());
            }
            self.by_debug.extend(look.by_debug.into_keys());
            self.all.extend(look.all);
        }
    }

    /// What `part` finds, looked for once.
    pub(super) fn of(part: usize) -> &'static Self {
        static FOUND: [OnceLock<Report>; PARTS.len()] = [const { OnceLock::new() }; PARTS.len()];
        FOUND[part].get_or_init(|| {
            const THREADS: usize = 4;
            let part = PARTS[part];
            let platform = match part {
                Part::Steps(platform) => platform,
                Part::Random => Platform::Terminal,
            };
            let fillings = &fillings(part);
            std::thread::scope(|scope| {
                let threads: Vec<_> = (0..THREADS)
                    .map(|thread| {
                        scope.spawn(move || {
                            let mut found = Self::default();
                            for (name, filling) in fillings.iter().skip(thread).step_by(THREADS) {
                                for end in ENDS {
                                    match run(*filling, end, platform) {
                                        Some(outcome) => found.run(name, end, outcome),
                                        None => found.not_ended.push(name.clone()),
                                    }
                                }
                            }
                            found
                        })
                    })
                    .collect();
                let mut found = Self::default();
                for thread in threads {
                    match thread.join() {
                        Ok(more) => found.add(more),
                        Err(panic) => std::panic::resume_unwind(panic),
                    }
                }
                found
            })
        })
    }
}
