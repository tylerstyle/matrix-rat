//! Saved sessions that a new login took the place of: they are set aside with the key of their
//! stores, so that these can still be opened. When an old one goes is in `old_logins.rs`.

use super::{PASSPHRASE, RECORD, Saved, parse};
use crate::matrix::auth::kv::{Kv, Refused, Unreadable};
use crate::matrix::auth::old_logins;

/// Where a saved session goes when a new login is written over it: its record under
/// `mr.previous.<n>.session` and its stores' passphrase under `mr.previous.<n>.passphrase`
/// (n from 1 to [`PREVIOUS_MOST`]). Its stores stay with them, and can still be opened,
/// until a logout discards them ([`remove_previous`]) or, 30 days later, a newer one of the
/// same account has taken its place ([`old_logins`]).
const PREVIOUS: &str = "mr.previous";

/// How many saved sessions are kept so: as many as the terminal keeps set-aside stores
/// (`storage::ASIDE_MOST`).
pub(crate) const PREVIOUS_MOST: usize = 20;

pub(crate) fn previous_keys(n: usize) -> (String, String) {
    (
        format!("{PREVIOUS}.{n}.session"),
        format!("{PREVIOUS}.{n}.passphrase"),
    )
}

/// Why a saved session could not be set aside, so that the new login is not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotSetAside {
    /// Every place for one is taken.
    Full,
    /// The browser refused to keep it (its storage is full, say).
    Refused,
}

/// A new login is about to write its record over the saved session (one that could not
/// be opened, another version's, a damaged one, another device's): the saved record and
/// its passphrase go to the first free `mr.previous.<n>`, which keeps its stores. Which
/// place, if there was a record to set aside. `now` (seconds since 1970, `None` where the
/// clock cannot be read) dates it. When it fails, nothing is changed but the dates of the
/// others that had none ([`old_logins::date_of_next`]).
pub(crate) fn set_aside(kv: &dyn Kv, now: Option<u64>) -> Result<Option<usize>, NotSetAside> {
    // What cannot be read is not set aside (nor written over: the login is not kept).
    let Some(record) = kv.read(RECORD).map_err(|Unreadable| NotSetAside::Refused)? else {
        // A passphrase alone names no stores: the start deleted them as unused already.
        return Ok(None);
    };
    let passphrase = kv
        .read(PASSPHRASE)
        .map_err(|Unreadable| NotSetAside::Refused)?
        .map(zeroize::Zeroizing::new);
    // A place that cannot be read may hold one: not free, and not "every place taken"
    // either (that would ask the user to clear the site's data).
    let mut unread = false;
    let n = (1..=PREVIOUS_MOST)
        .find(|&n| {
            let (record, passphrase) = previous_keys(n);
            match (kv.read(&record), kv.read(&passphrase)) {
                (Ok(None), Ok(None)) => true,
                (Err(Unreadable), _) | (_, Err(Unreadable)) => {
                    unread = true;
                    false
                }
                _ => false,
            }
        })
        .ok_or(if unread {
            NotSetAside::Refused
        } else {
            NotSetAside::Full
        })?;
    // Its tokens stay behind: a session set aside is not used from here, and they
    // would be live tokens kept for nothing. What cannot be parsed goes as it is.
    let record = match parse(&record) {
        Saved::Record(mut parsed) => {
            parsed.tokens = None;
            parsed.set_aside_at =
                old_logins::date_of_next(kv, now).map_err(|Refused| NotSetAside::Refused)?;
            serde_json::to_string(&parsed).map_err(|_| NotSetAside::Refused)?
        }
        Saved::None | Saved::OtherVersion | Saved::Damaged => record,
    };
    let (record_key, passphrase_key) = previous_keys(n);
    let written = kv
        .set_of_login(&record_key, &record)
        .and_then(|()| match &passphrase {
            Some(passphrase) => kv.set_of_login(&passphrase_key, passphrase),
            None => Ok(()),
        });
    if written.is_err() {
        kv.remove(&record_key);
        kv.remove(&passphrase_key);
        return Err(NotSetAside::Refused);
    }
    Ok(Some(n))
}

/// The new login a [`set_aside`] was for was not kept: the saved session is still in
/// its place, and the copy goes.
pub(crate) fn unset_aside(kv: &dyn Kv, n: usize) {
    let (record, passphrase) = previous_keys(n);
    kv.remove(&record);
    kv.remove(&passphrase);
}

/// The places of the sessions set aside of the account `user`.
pub(crate) fn previous_of(kv: &dyn Kv, user: &str) -> Vec<usize> {
    (1..=PREVIOUS_MOST)
        .filter(|&n| {
            let (record, _) = previous_keys(n);
            matches!(
                kv.read(&record),
                Ok(Some(text)) if matches!(parse(&text), Saved::Record(previous) if previous.user == user)
            )
        })
        .collect()
}

/// Logging out as `user`: the sessions set aside of the same account go too, with their
/// passphrases (the next start deletes their stores). Those of other accounts, and those
/// whose account is not known (another version's, a damaged one, one that cannot be
/// read, or any when `user` is not known), stay with their stores: their keys may exist
/// nowhere else.
pub(crate) fn remove_previous(kv: &dyn Kv, user: Option<&str>) {
    let Some(user) = user else {
        return;
    };
    for n in previous_of(kv, user) {
        unset_aside(kv, n);
    }
}

#[cfg(test)]
mod tests;
