//! Old logins do not stay in the browser for ever. A login written over a saved session
//! sets that one aside with its stores ([`record::set_aside`]). Of each account the
//! session set aside last stays until a logout; the others go once they have been set
//! aside for 30 days ([`drop_old`]). One whose stores or passphrase are gone already cannot
//! be opened again: it takes nobody's place.
//!
//! Which one was set aside last is told by the dates, across all accounts and whatever the
//! clock did ([`Aside::order`]). For that, no two are the same, and one that is given a date
//! ([`date_all`]) stays between those before and after it: also when the page ends in the
//! middle, or the browser refuses one. What an older build sets aside has no date; it is
//! later than all that have one. Only between several of those the place has to tell, which
//! is wrong where a logout had freed a lower one in between.
//!
//! What goes is gone for good, keys and all: whatever is in doubt keeps it. It goes the way
//! a logout goes: its stores are noted ([`record::LOGGED_OUT`]), its entries removed, and
//! the next start deletes the databases, if nothing names them any more
//! ([`record::logged_out_stores`]). A page can end between any two of these steps:
//! - noted, the entries still there: they name the stores, so the start keeps them, and the
//!   next running session tries again;
//! - the passphrase removed, the record still there: the same;
//! - a store that no entry names, noted or not: the start deletes it as unused;
//! - a start that ends, or that the browser puts to sleep, in the middle of deleting (the page
//!   may then ask for no more): the stores stay noted until all their databases are gone, and
//!   the start after it goes on.
//!
//! The terminal's sessions set aside (`store.previous.<n>`) stay as they are.

use super::format;
use super::kv::{Kv, Refused, Unreadable};
use super::record::{self, Record, Saved};

/// How long a session stays set aside, in seconds, once a newer one of its account is: 30
/// days, and as many seconds as a date may be too early so that all differ ([`date_all`]).
const KEPT_FOR: u64 = 30 * 24 * 60 * 60 + record::PREVIOUS_MOST as u64;
/// 2026-01-01 (UTC), before the first build that dates sessions set aside: a date before it
/// is none.
const FIRST_DATE: u64 = 1_767_225_600;
/// A clock that says less is wrong. With the seconds that [`date_all`] goes back from it.
const FIRST_NOW: u64 = FIRST_DATE + record::PREVIOUS_MOST as u64;
/// 2100-01-01 (UTC), the date of a session set aside by a clock that is wrong. It is in the
/// future, so the days begin once the clock is right ([`drop_old`]), and it keeps the order.
const NO_CLOCK: u64 = 4_102_444_800;
/// The date's name in the record ([`Record::set_aside_at`]).
const DATE: &str = "set_aside_at";
/// The same of [`Record::queue_taken`].
const QUEUE: &str = "queue_taken";
/// The same of [`Record::gives_drafts`].
const DRAFTS: &str = "gives_drafts";
/// How many stores may be noted once this has added its own: a logout after it still has
/// room for all of its account's, and pushes none out that is still to be deleted.
const NOTED_MOST: usize = record::LOGGED_OUT_MOST - (record::PREVIOUS_MOST + 1);

/// A session set aside that this build can read.
struct Aside {
    /// Its place.
    n: usize,
    /// The record, as it is kept.
    text: String,
    record: Record,
    /// Whether the passphrase of its stores is there.
    passphrase: bool,
}

impl Aside {
    /// Its date, if it has one: also one in the future, from a clock that was wrong.
    fn dated(&self) -> Option<u64> {
        self.record.set_aside_at.filter(|at| *at >= FIRST_DATE)
    }

    /// What tells the one set aside last. Those without a date come after all that have one:
    /// whenever this build sets one aside, it dates the others too, so an older build left
    /// them since. Between those, and between equal dates (which this build never gives),
    /// the place tells.
    fn order(&self) -> (bool, Option<u64>, usize) {
        let dated = self.dated();
        (dated.is_none(), dated, self.n)
    }

    /// Whether its stores are there, among the page's databases `names`, with their key.
    fn can_open(&self, names: &[String]) -> bool {
        self.passphrase && record::stores_exist(names, &self.record.store)
    }

    fn is_old(&self, now: u64) -> bool {
        self.dated()
            .is_some_and(|at| now.saturating_sub(at) >= KEPT_FOR)
    }

    /// What waited in it is in a newer store, and so are its drafts. (A build that knew nothing
    /// of these has marked only the first.)
    fn is_taken(&self) -> bool {
        self.record.queue_taken == Some(true) && !self.record.gives_drafts
    }

    /// Whether a message may still wait in it that did not come back in a later session. (The
    /// keys are not needed for that, but what opens the queue is.)
    fn keeps_a_queue(&self, names: &[String]) -> bool {
        let mut state = record::state_databases(&self.record.store).into_iter();
        !self.is_taken() && self.passphrase && state.all(|name| names.contains(&name))
    }

    /// Dates it.
    fn date(&mut self, kv: &dyn Kv, at: u64) -> Result<(), Refused> {
        self.write(kv, DATE, at.into(), &[])?;
        self.record.set_aside_at = Some(at);
        Ok(())
    }

    /// Writes one field, and takes out what `without` names. The rest of the record stays as it
    /// is, with what this build does not know.
    fn write(
        &mut self,
        kv: &dyn Kv,
        field: &str,
        to: serde_json::Value,
        without: &[&str],
    ) -> Result<(), Refused> {
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&self.text).map_err(|_| Refused)?;
        fields.insert(field.to_owned(), to);
        for field in without {
            fields.remove(*field);
        }
        let text = serde_json::to_string(&fields).map_err(|_| Refused)?;
        let (record, _) = record::previous_keys(self.n);
        kv.set_of_login(&record, &text)?;
        self.text = text;
        Ok(())
    }
}

/// What the places of the sessions set aside hold.
struct Places {
    /// The sessions that this build can read.
    aside: Vec<Aside>,
    /// What is kept in the places of the others (another version's, damaged).
    others: Vec<String>,
    /// The browser would not let one be read: it may be the newest of its account, or name
    /// any store.
    unread: bool,
}

fn places(kv: &dyn Kv) -> Places {
    let mut places = Places {
        aside: Vec::new(),
        others: Vec::new(),
        unread: false,
    };
    for n in 1..=record::PREVIOUS_MOST {
        let (record, passphrase) = record::previous_keys(n);
        let (Ok(text), Ok(passphrase)) = (
            kv.read(&record),
            kv.read(&passphrase)
                .map(|key| key.map(zeroize::Zeroizing::new).is_some()),
        ) else {
            places.unread = true;
            continue;
        };
        let Some(text) = text else {
            continue;
        };
        match record::parse(&text) {
            Saved::Record(record) => places.aside.push(Aside {
                n,
                text,
                record,
                passphrase,
            }),
            Saved::None | Saved::OtherVersion | Saved::Damaged => places.others.push(text),
        }
    }
    places
}

/// Dates those of `aside` that have no date or one after `last`, and leaves them all in
/// their order. From the newest on, each gets the latest second that is free, until one is
/// reached that is dated earlier than that: it and all before it keep their dates. So a
/// date that could stay is moved only where the ones after it need its second, and all lie
/// less than [`record::PREVIOUS_MOST`] seconds before `last` that are given here.
///
/// The earliest is written first, and nothing after one that is refused: those not written
/// yet have a later date than those that are, or none, and stay the newer ones.
fn date_all(kv: &dyn Kv, aside: &mut [Aside], last: u64) -> Result<(), Refused> {
    aside.sort_by_key(Aside::order);
    let mut free = last;
    let mut from = aside.len();
    while from > 0 && aside[from - 1].dated().is_none_or(|at| at > free) {
        from -= 1;
        free -= 1;
    }
    for (one, at) in aside[from..].iter_mut().zip(free + 1..) {
        one.date(kv, at)?;
    }
    Ok(())
}

/// The date of a session that is set aside now (`now`: seconds since 1970): later than all
/// the others', also where the clock was set back since, for it is the newest. So those an
/// older build left without a date get theirs first; where the browser refuses one, the new
/// one is not to be set aside (there is no room for it either). None while a place cannot be
/// read, whose date it may have to be later than: having none, it is.
pub(crate) fn date_of_next(kv: &dyn Kv, now: Option<u64>) -> Result<Option<u64>, Refused> {
    let now = now.filter(|now| *now >= FIRST_NOW).unwrap_or(NO_CLOCK);
    let Places {
        mut aside, unread, ..
    } = places(kv);
    let latest = aside.iter().filter_map(Aside::dated).max();
    let undated = aside.iter().filter(|one| one.dated().is_none()).count() as u64;
    let next = latest.map_or(now, |latest| now.max(latest.saturating_add(undated + 1)));
    date_all(kv, &mut aside, next - 1)?;
    Ok((!unread).then_some(next))
}

/// Removes the sessions set aside for 30 days or longer, but for the newest of each account,
/// and notes their stores for the next start to delete. How many. Those without a date, or
/// with one that cannot be right (from a clock that was wrong), are dated `now`, or a few
/// seconds before, and their 30 days begin. `names`: the page's databases.
///
/// Only while the saved session is the running one (`user`, `device`): nothing beside a
/// record or a mark of another version, or one that cannot be read. `now` is a clock that
/// can be trusted: the server has answered this session, over TLS.
pub(crate) fn drop_old(kv: &dyn Kv, names: &[String], user: &str, device: &str, now: u64) -> usize {
    let mark = kv
        .read(record::FORMAT)
        .map(|text| format::read(text.as_deref()));
    if now < FIRST_NOW || !matches!(mark, Ok(format::Found::Usable { .. })) {
        return 0;
    }
    let running = match record::read(kv) {
        Saved::Record(saved) if saved.user == user && saved.device == device && !saved.ended => {
            saved.store
        }
        Saved::Record(_) | Saved::None | Saved::OtherVersion | Saved::Damaged => return 0,
    };
    let Places {
        mut aside,
        others,
        unread: false,
    } = places(kv)
    else {
        return 0;
    };
    if date_all(kv, &mut aside, now).is_err() {
        return 0;
    }
    // A copy of the running session (a page that ended in the middle of a login leaves one)
    // is no earlier login: it goes with that session, and is not the newest of any.
    aside.retain(|one| one.record.store != running);
    let mut old = old_ones(&aside, &others, names, now);
    if note(kv, &mut old).is_err() {
        return 0;
    }
    for one in &old {
        // The record last: while it is there, its stores are kept and this is tried again. A
        // passphrase alone would hold its place for good.
        let (record, passphrase) = record::previous_keys(one.n);
        kv.remove(&passphrase);
        kv.remove(&record);
    }
    old.len()
}

/// Those of `aside` that are to go: old, with a newer one of their account that can be opened,
/// with no queue that nobody has looked into, and with stores that no other place names
/// (`others`: what the places hold that this build cannot read).
fn old_ones<'a>(
    aside: &'a [Aside],
    others: &[String],
    names: &[String],
    now: u64,
) -> Vec<&'a Aside> {
    let (old, kept): (Vec<&Aside>, Vec<&Aside>) = aside.iter().partition(|one| {
        let newer = |other: &Aside| {
            other.record.user == one.record.user
                && other.order() > one.order()
                && other.can_open(names)
        };
        one.is_old(now) && !one.keeps_a_queue(names) && aside.iter().any(newer)
    });
    old.into_iter()
        .filter(|one| {
            let store = one.record.store.as_str();
            !kept.iter().any(|kept| kept.record.store == store)
                && !others.iter().any(|text| text.contains(store))
        })
        .collect()
}

/// A session set aside whose send queue was not looked into yet (`matrix::waited`).
pub(in crate::matrix) struct Queue {
    n: usize,
    pub store: String,
    /// It ended in this build, not in an older one.
    pub ended_here: bool,
    /// See [`Record::gives_drafts`].
    pub gives_drafts: bool,
    /// What waited in it was taken by a build that knew nothing of its drafts: these are still
    /// to come.
    pub only_drafts: bool,
}

/// Those of the account `user`, the oldest first. None while the saved session cannot be read:
/// one of them may be a copy of it (a page that ended in the middle of a login leaves one), and
/// what waits in the running session goes out by itself.
pub(in crate::matrix) fn left_queues(kv: &dyn Kv, user: &str) -> Vec<Queue> {
    let Some(running) = record::read(kv)
        .stores_in_use()
        .map(|it| it.map(str::to_owned))
    else {
        return Vec::new();
    };
    let mut aside = places(kv).aside;
    aside.sort_by_key(Aside::order);
    aside
        .into_iter()
        .filter(|one| {
            one.record.user == user
                && !one.is_taken()
                && running.as_ref() != Some(&one.record.store)
        })
        .map(|one| Queue {
            n: one.n,
            store: one.record.store,
            ended_here: one.record.queue_taken == Some(false),
            gives_drafts: one.record.gives_drafts,
            only_drafts: one.record.queue_taken == Some(true),
        })
        .collect()
}

/// The passphrase of its stores.
pub(in crate::matrix) fn passphrase_of(
    kv: &dyn Kv,
    queue: &Queue,
) -> Option<zeroize::Zeroizing<String>> {
    let (_, passphrase) = record::previous_keys(queue.n);
    kv.read(&passphrase).ok()?.map(zeroize::Zeroizing::new)
}

/// Notes that what waited in it is in a newer store, and its drafts: no start looks into it again.
pub(in crate::matrix) fn mark_queue_taken(kv: &dyn Kv, queue: &Queue) -> Result<(), Refused> {
    let mut aside = places(kv).aside.into_iter();
    let mut one = aside
        .find(|one| one.n == queue.n && one.record.store == queue.store)
        .ok_or(Refused)?;
    one.write(kv, QUEUE, true.into(), &[DRAFTS])
}

/// Notes the stores of `old` for the next start to delete. Those there is no room for leave
/// `old`: they stay, and go another time.
fn note(kv: &dyn Kv, old: &mut Vec<&Aside>) -> Result<(), Refused> {
    // Only added to: a list that cannot be read, or is none that this build knows, stays as
    // it is, and so does what a longer one holds. It names the stores of a logout.
    let mut listed = record::logged_out_list(kv).map_err(|Unreadable| Refused)?;
    let before = listed.len();
    old.retain(|one| {
        let store = &one.record.store;
        let there = listed.contains(store);
        if !there && listed.len() < NOTED_MOST {
            listed.push(store.clone());
            return true;
        }
        there
    });
    if listed.len() == before {
        return Ok(());
    }
    let text = serde_json::to_string(&listed).map_err(|_| Refused)?;
    kv.set(record::LOGGED_OUT, &text)
}

/// [`drop_old`] for this page, whose running session is `running`, and what the logout's
/// confirmation says of its account's earlier sessions then. Nothing where the databases
/// cannot be listed (no start could delete them), and nothing once this page may not write
/// any more: another one may run the session.
#[cfg(target_family = "wasm")]
pub(in crate::matrix) async fn drop_old_of_page(
    running: super::ReauthTarget,
    events: crate::matrix::MatrixEventTx,
) {
    let Some(names) = super::page::database_names().await else {
        return;
    };
    // In one go from here on: the page cannot freeze in between.
    if super::browser::is_browser_write_fenced() {
        return;
    }
    let (Some(local), Some(now)) = (
        super::kv::PageStorage::local(),
        crate::crash::now_utc_secs(),
    ) else {
        return;
    };
    let gone = drop_old(&local, &names, &running.user_id, &running.device_id, now);
    if gone > 0 {
        super::page::log_count(
            "old logins removed, their stores go at the next start",
            gone,
        );
        let left = record::previous_of(&local, &running.user_id).len();
        let _ = events.send(crate::matrix::MatrixEvent::EarlierStores(left));
    }
}

#[cfg(test)]
mod tests;
