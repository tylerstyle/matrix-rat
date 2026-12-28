//! What the rules say beside what `send_retry` does, for one to read who runs the worker's tests with
//! `--nocapture`: each thing the owner hears, and for each message that was sent how long the rules
//! held its room meanwhile, and why, and when the old code had it on. This goes with the old code.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use matrix_sdk::ruma::OwnedRoomId;

use super::*;
use crate::matrix::outbox::Hold;

/// The sessions so far, in all tests.
static SESSIONS: AtomicUsize = AtomicUsize::new(0);

/// Of each message that was sent, why the rules held it while the old code let it go. By the address
/// of the server, as each test has one of its own.
static HELD: Mutex<BTreeMap<String, Vec<BTreeSet<&'static str>>>> = Mutex::new(BTreeMap::new());

fn known_as(server: &str) -> String {
    server.trim_end_matches('/').to_owned()
}

/// What was noted at the server with this address: see [`HELD`].
pub(in crate::matrix) fn held_beside(server: &str) -> Vec<BTreeSet<&'static str>> {
    let held = HELD.lock().unwrap();
    held.get(&known_as(server)).cloned().unwrap_or_default()
}

pub(super) struct Beside {
    session: usize,
    server: String,
    began: Instant,
    rooms: BTreeMap<OwnedRoomId, Waits>,
}

/// A room where something waits: what was so, from when on.
#[derive(Default)]
struct Waits {
    rules: Vec<(Instant, &'static str)>,
    old: Vec<(Instant, &'static str)>,
    held: BTreeSet<&'static str>,
}

fn note(of: &mut Vec<(Instant, &'static str)>, now: Instant, word: &'static str) {
    if of.last().is_none_or(|(_, last)| *last != word) {
        of.push((now, word));
    }
}

fn since(of: &[(Instant, &'static str)], now: Instant) -> String {
    let ago = |(at, word): &(Instant, &str)| {
        let ago = now.saturating_duration_since(*at).as_millis();
        format!("{word}@-{ago}")
    };
    of.iter().map(ago).collect::<Vec<_>>().join(" ")
}

fn word(hold: Hold) -> &'static str {
    match hold {
        Hold::Over => "over",
        Hold::Fenced => "fenced",
        Hold::Paused => "paused",
        Hold::Failed { .. } => "failed",
        Hold::Down { .. } => "down",
        Hold::List { .. } => "list",
        Hold::People { .. } => "people",
    }
}

impl Beside {
    pub(super) fn new(client: &Client, now: Instant) -> Self {
        Self {
            session: SESSIONS.fetch_add(1, Ordering::SeqCst),
            server: known_as(client.homeserver().as_str()),
            began: now,
            rooms: BTreeMap::new(),
        }
    }

    fn says(&self, now: Instant, what: &str) {
        let at = now.saturating_duration_since(self.began).as_millis();
        println!("BESIDE #{} {at} {what}", self.session);
    }

    pub(super) fn hears(&mut self, heard: &Heard, now: Instant) {
        let what = match heard {
            Heard::Time(_) => return,
            Heard::Fence => "fence".to_owned(),
            Heard::Told(Told::Input(input)) => format!("{input:?}"),
            Heard::Told(Told::Resumed(_)) => "Resumed".to_owned(),
            Heard::Told(Told::TryAll) => "TryAll".to_owned(),
            Heard::Told(Told::Overdue(_)) => "Overdue".to_owned(),
            Heard::News(Ok(news)) => {
                if let RoomSendQueueUpdate::SentEvent { .. } = news.update {
                    let mut waits = self.rooms.remove(&news.room_id).unwrap_or_default();
                    // (The old code may have had it on since the last turn.)
                    let last = waits.rules.last().map(|(_, hold)| *hold);
                    waits.held.extend(last.filter(|hold| *hold != "goes"));
                    let mut held = HELD.lock().unwrap();
                    held.entry(self.server.clone())
                        .or_default()
                        .push(waits.held);
                    drop(held);
                    let (rules, old) = (since(&waits.rules, now), since(&waits.old, now));
                    self.says(now, &format!("SENT rules: {rules} | old: {old}"));
                }
                format!("{:?}", input_of(news.clone()))
            }
            Heard::News(Err(_)) => "news lost".to_owned(),
            Heard::List(fresh) => format!("List {fresh}"),
            Heard::Answers(Ok(answers)) => format!("{answers:?}"),
            Heard::Answers(Err(_)) => "a look broke down".to_owned(),
        };
        self.says(now, &format!("hears {what}"));
    }

    pub(super) fn turned(&mut self, client: &Client, rules: &Rules, now: Instant, fenced: bool) {
        for id in rules.waiting() {
            let waits = self.rooms.entry(id.clone()).or_default();
            let hold = rules.holds(&id, now, fenced).map_or("goes", word);
            note(&mut waits.rules, now, hold);
            // (To ask a room for its queue would open it. With this one on the SDK has done that.)
            let is_on = client.send_queue().is_enabled()
                && client
                    .get_room(&id)
                    .is_some_and(|room| room.send_queue().is_enabled());
            note(&mut waits.old, now, if is_on { "on" } else { "off" });
            if is_on && hold != "goes" {
                waits.held.insert(hold);
            }
        }
    }
}
