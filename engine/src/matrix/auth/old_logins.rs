//! Old logins do not stay in the browser for ever. A login written over a saved session
//! sets that one aside with its stores ([`record::set_aside`]). Of each account the
//! session set aside last stays until a logout; the others go once they have been set
//! aside for 30 days ([`drop_old`]). One whose stores or passphrase are gone already cannot
//! be opened again: it takes nobody's place.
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

/// How long a session stays set aside, in seconds, once a newer one of its account is.
const KEPT_FOR: u64 = 30 * 24 * 60 * 60;
/// 2026-01-01 (UTC), before the first build that dates sessions set aside: a clock that
/// says less is wrong, and so is a date that does.
const FIRST_DATE: u64 = 1_767_225_600;
/// The date's name in the record ([`Record::set_aside_at`]).
const DATE: &str = "set_aside_at";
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
    /// What tells the one set aside last: its date, and between equal ones the place.
    fn order(&self) -> (Option<u64>, usize) {
        (self.record.set_aside_at, self.n)
    }

    /// Whether its date can be right, on a clock that says `now`.
    fn is_dated(&self, now: u64) -> bool {
        self.record
            .set_aside_at
            .is_some_and(|at| (FIRST_DATE..=now).contains(&at))
    }

    /// Whether its stores are there, among the page's databases `names`, with their key.
    fn can_open(&self, names: &[String]) -> bool {
        self.passphrase && record::stores_exist(names, &self.record.store)
    }

    fn is_old(&self, now: u64) -> bool {
        self.record
            .set_aside_at
            .is_some_and(|at| now.saturating_sub(at) >= KEPT_FOR)
    }

    /// Dates it. The rest of the record stays as it is, with what this build does not know.
    fn date(&mut self, kv: &dyn Kv, at: u64) -> Result<(), Refused> {
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&self.text).map_err(|_| Refused)?;
        fields.insert(DATE.to_owned(), at.into());
        let text = serde_json::to_string(&fields).map_err(|_| Refused)?;
        let (record, _) = record::previous_keys(self.n);
        kv.set(&record, &text)?;
        self.text = text;
        self.record.set_aside_at = Some(at);
        Ok(())
    }
}

/// The sessions set aside that this build can read, and what is kept in the places of the
/// others (another version's, damaged). An error where the browser would not let one be
/// read: it may be the newest of its account, or name any store.
fn places(kv: &dyn Kv) -> Result<(Vec<Aside>, Vec<String>), Unreadable> {
    let mut aside = Vec::new();
    let mut others = Vec::new();
    for n in 1..=record::PREVIOUS_MOST {
        let (record, passphrase) = record::previous_keys(n);
        let text = kv.read(&record)?;
        let passphrase = kv.read(&passphrase)?.map(zeroize::Zeroizing::new).is_some();
        let Some(text) = text else {
            continue;
        };
        match record::parse(&text) {
            Saved::Record(record) => aside.push(Aside {
                n,
                text,
                record,
                passphrase,
            }),
            Saved::None | Saved::OtherVersion | Saved::Damaged => others.push(text),
        }
    }
    Ok((aside, others))
}

/// Dates `due`, the last of them `last` and each one before it a second earlier: they keep
/// the order they have, and those without a date go by their places. The earliest is written
/// first, and nothing after one that is refused, so that what is dated later is newer.
fn date_all(kv: &dyn Kv, mut due: Vec<&mut Aside>, last: u64) -> Result<(), Refused> {
    due.sort_by_key(|one| one.order());
    for (after, one) in (0..due.len() as u64).rev().zip(due) {
        one.date(kv, last.saturating_sub(after))?;
    }
    Ok(())
}

/// The date of a session that is set aside now (`now`: seconds since 1970): later than all
/// the others', also where the clock was set back since, for it is the newest. So those an
/// older build left without a date get theirs first. None where that cannot be done, or the
/// clock is wrong: [`drop_old`] then dates them all.
pub(crate) fn date_of_next(kv: &dyn Kv, now: Option<u64>) -> Option<u64> {
    let now = now.filter(|now| *now >= FIRST_DATE)?;
    let (mut aside, _) = places(kv).ok()?;
    let latest = aside.iter().filter_map(|one| one.record.set_aside_at).max();
    let due: Vec<&mut Aside> = aside
        .iter_mut()
        .filter(|one| one.record.set_aside_at.is_none())
        .collect();
    let next = latest.map_or(now, |latest| {
        now.max(latest.saturating_add(due.len() as u64 + 1))
    });
    date_all(kv, due, next - 1).ok()?;
    Some(next)
}

/// Removes the sessions set aside for 30 days or longer, but for the newest of each account,
/// and notes their stores for the next start to delete. How many. Those without a date, or
/// with one that cannot be right (from a clock that was wrong), are dated `now`, and their
/// 30 days begin. `names`: the page's databases.
///
/// Only while the saved session is the running one (`user`, `device`): nothing beside a
/// record or a mark of another version, or one that cannot be read. `now` is a clock that
/// can be trusted: the server has answered this session, over TLS.
pub(crate) fn drop_old(kv: &dyn Kv, names: &[String], user: &str, device: &str, now: u64) -> usize {
    let mark = kv
        .read(record::FORMAT)
        .map(|text| format::read(text.as_deref()));
    if now < FIRST_DATE || !matches!(mark, Ok(format::Found::Usable { .. })) {
        return 0;
    }
    let running = match record::read(kv) {
        Saved::Record(saved) if saved.user == user && saved.device == device && !saved.ended => {
            saved.store
        }
        Saved::Record(_) | Saved::None | Saved::OtherVersion | Saved::Damaged => return 0,
    };
    let Ok((mut aside, others)) = places(kv) else {
        return 0;
    };
    // A copy of the running session (a page that ended in the middle of a login leaves one)
    // is no earlier login: it goes with that session, and is not the newest of any.
    aside.retain(|one| one.record.store != running);
    let due = aside.iter_mut().filter(|one| !one.is_dated(now)).collect();
    if date_all(kv, due, now).is_err() {
        return 0;
    }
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

/// Those of `aside` that are to go: old, with a newer one of their account that can be
/// opened, and with stores that no other place names (`others`: what the places hold that
/// this build cannot read).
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
        one.is_old(now) && aside.iter().any(newer)
    });
    old.into_iter()
        .filter(|one| {
            let store = one.record.store.as_str();
            !kept.iter().any(|kept| kept.record.store == store)
                && !others.iter().any(|text| text.contains(store))
        })
        .collect()
}

/// Notes the stores of `old` for the next start to delete. Those there is no room for leave
/// `old`: they stay, and go another time.
fn note(kv: &dyn Kv, old: &mut Vec<&Aside>) -> Result<(), Refused> {
    // A list that cannot be read is not written over: it names the stores of a logout.
    kv.read(record::LOGGED_OUT).map_err(|Unreadable| Refused)?;
    let mut listed = record::logged_out_listed(kv);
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
