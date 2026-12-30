//! A logout: what goes at once, and the list of the stores that the next start has to delete, also
//! where it cannot tell which others are in use.

use super::databases::is_store_prefix;
use super::set_aside::{PREVIOUS_MOST, previous_keys, previous_of, remove_previous};
use super::{Saved, parse, read, remove};
use crate::matrix::auth::kv::{Kv, Unreadable};

/// The stores of sessions logged out here, which the next start deletes even where it
/// cannot tell every store it keeps (a damaged `mr.previous.<n>`): a JSON list of store
/// prefixes, at most [`LOGGED_OUT_MOST`].
pub(crate) const LOGGED_OUT: &str = "mr.logged_out";

pub(crate) const LOGGED_OUT_MOST: usize = 64;

/// Before the server is told of a logout: the saved session and its passphrase go, and
/// the account's sessions set aside with theirs, as the logout's confirmation said
/// ([`remove_previous`]); their stores are noted for the next start to delete. Nothing
/// is set aside: it is being logged out. A page closed before the server answers thus
/// leaves nothing of the account behind either. `user` is the account logged out, for
/// a record that cannot be read.
pub(crate) fn drop_for_logout(kv: &dyn Kv, user: &str) {
    let ours = match read(kv) {
        Saved::Record(saved) => saved.user,
        Saved::None | Saved::OtherVersion | Saved::Damaged => user.to_owned(),
    };
    note_logged_out(kv, &stores_of_user(kv, Some(&ours)));
    remove(kv);
    remove_previous(kv, Some(&ours));
}

/// The stores of a session being logged out (and of its sessions set aside), noted so
/// that the next start deletes them even if it cannot tell every store it keeps. Best
/// effort; the oldest go beyond [`LOGGED_OUT_MOST`].
///
/// A list that cannot be read, or is none, is written over: these are the stores the user
/// wants gone now. No start could use a list that is none, and what an unreadable one named
/// is still deleted as unused by every start that can tell which stores it keeps.
pub(crate) fn note_logged_out(kv: &dyn Kv, stores: &[String]) {
    let mut listed = logged_out_list(kv).unwrap_or_default();
    for store in stores {
        if is_store_prefix(store) && !listed.contains(store) {
            listed.push(store.clone());
        }
    }
    let extra = listed.len().saturating_sub(LOGGED_OUT_MOST);
    listed.drain(..extra);
    if let Ok(text) = serde_json::to_string(&listed) {
        let _ = kv.set(LOGGED_OUT, &text);
    }
}

/// The list as it is kept, however long and whatever it names: for those who write it
/// again. An error where it cannot be read, or something else is kept there.
pub(crate) fn logged_out_list(kv: &dyn Kv) -> Result<Vec<String>, Unreadable> {
    match kv.read(LOGGED_OUT)? {
        Some(text) => serde_json::from_str(&text).map_err(|_| Unreadable),
        None => Ok(Vec::new()),
    }
}

/// The stores that the list names, as many as a start takes from it.
pub(crate) fn logged_out_listed(kv: &dyn Kv) -> Vec<String> {
    logged_out_list(kv)
        .unwrap_or_default()
        .into_iter()
        .filter(|store| is_store_prefix(store))
        .take(LOGGED_OUT_MOST)
        .collect()
}

/// The stores of sessions logged out here (or set aside long ago,
/// [`crate::matrix::auth::old_logins`]) that the start may delete: those that neither the
/// saved session nor one set aside names. None while one of these cannot be read: it may
/// name any of them. One that is damaged, or another version's, keeps those that its text
/// names.
pub(crate) fn logged_out_stores(kv: &dyn Kv) -> Vec<String> {
    let mut named = Vec::new();
    match read(kv) {
        Saved::Record(record) => named.push(record.store),
        Saved::None => {}
        Saved::OtherVersion | Saved::Damaged => return Vec::new(),
    }
    let mut unknown = Vec::new();
    for n in 1..=PREVIOUS_MOST {
        let (record, _) = previous_keys(n);
        match kv.read(&record) {
            Ok(None) => {}
            Ok(Some(text)) => match parse(&text) {
                Saved::Record(previous) => named.push(previous.store),
                Saved::None | Saved::OtherVersion | Saved::Damaged => unknown.push(text),
            },
            Err(Unreadable) => return Vec::new(),
        }
    }
    logged_out_listed(kv)
        .into_iter()
        .filter(|store| {
            !named.contains(store) && !unknown.iter().any(|text| text.contains(store.as_str()))
        })
        .collect()
}

/// The stores in `deleted` are gone: they leave the list. All else that it names stays, and
/// so does a list that cannot be read, or is none.
pub(crate) fn forget_logged_out(kv: &dyn Kv, deleted: &[String]) {
    let Ok(mut listed) = logged_out_list(kv) else {
        return;
    };
    let before = listed.len();
    listed.retain(|store| !deleted.contains(store));
    if listed.len() == before {
        return;
    }
    if listed.is_empty() {
        kv.remove(LOGGED_OUT);
    } else if let Ok(text) = serde_json::to_string(&listed) {
        let _ = kv.set(LOGGED_OUT, &text);
    }
}

/// The stores of the account `user`'s session and its sessions set aside: what its
/// logout discards.
pub(crate) fn stores_of_user(kv: &dyn Kv, user: Option<&str>) -> Vec<String> {
    let Some(user) = user else {
        return Vec::new();
    };
    let mut stores = Vec::new();
    if let Saved::Record(record) = read(kv)
        && record.user == user
    {
        stores.push(record.store);
    }
    for n in previous_of(kv, user) {
        let (record, _) = previous_keys(n);
        if let Ok(Some(text)) = kv.read(&record)
            && let Saved::Record(previous) = parse(&text)
        {
            stores.push(previous.store);
        }
    }
    stores
}

#[cfg(test)]
mod tests;
