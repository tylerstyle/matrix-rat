//! The browser's databases by their names: which are ours, which stores they belong to, and which
//! ones a start deletes before anything opens them. Also how the names and keys of new stores are
//! made.

use super::set_aside::{PREVIOUS_MOST, previous_keys};
use super::{Saved, parse, read};
use crate::matrix::auth::kv::Kv;

/// Every store's name starts so (`mr-` and 24 hex digits), then the SDK's own
/// (`{prefix}`, `{prefix}::matrix-sdk-crypto`, …; a migration's copy
/// `backup-{prefix}-{time}`). Not the test build's `mrw-` (step 19).
const STORE_PREFIX: &str = "mr-";

/// Random bytes in a store's name: 24 hex digits.
pub(crate) const STORE_RANDOM: usize = 12;

/// Random bytes in a passphrase: 64 hex digits.
pub(crate) const PASSPHRASE_RANDOM: usize = 32;

const MIGRATION_COPY: &str = "backup-";

/// The databases of ours among `names` that belong to one of `stores`.
pub(crate) fn databases_of(names: &[String], stores: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| store_of(name).is_some_and(|store| stores.iter().any(|s| s == store)))
        .cloned()
        .collect()
}

/// The stores of the saved session and of every session set aside: the ones a start
/// must not delete. `None` when one of them is not known (another version's record, a
/// damaged one): then no store is ours to delete.
pub(crate) fn stores_kept(kv: &dyn Kv) -> Option<Vec<String>> {
    let mut kept = Vec::new();
    if let Some(store) = read(kv).stores_in_use()? {
        kept.push(store.to_owned());
    }
    for n in 1..=PREVIOUS_MOST {
        let (record, _) = previous_keys(n);
        // One that cannot be read may name any of them.
        if let Some(text) = kv.read(&record).ok()? {
            match parse(&text) {
                Saved::Record(previous) => kept.push(previous.store),
                Saved::None | Saved::OtherVersion | Saved::Damaged => return None,
            }
        }
    }
    Some(kept)
}

/// A new store's name, from [`STORE_RANDOM`] random bytes.
pub(crate) fn new_store_prefix(random: &[u8; STORE_RANDOM]) -> String {
    format!("{STORE_PREFIX}{}", hex(random))
}

/// A new passphrase, from [`PASSPHRASE_RANDOM`] random bytes.
pub(crate) fn new_passphrase(random: &[u8; PASSPHRASE_RANDOM]) -> String {
    hex(random)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `name` is a store's name as [`new_store_prefix`] makes them.
pub(super) fn is_store_prefix(name: &str) -> bool {
    name.strip_prefix(STORE_PREFIX).is_some_and(|random| {
        random.len() == STORE_RANDOM * 2
            && random
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// The store a database of ours belongs to (its prefix), or None for one that is not
/// ours.
pub(super) fn store_of(database: &str) -> Option<&str> {
    let (copy, name) = match database.strip_prefix(MIGRATION_COPY) {
        Some(rest) => (true, rest),
        None => (false, database),
    };
    let end = STORE_PREFIX.len() + STORE_RANDOM * 2;
    let prefix = name.get(..end).filter(|prefix| is_store_prefix(prefix))?;
    let rest = &name[end..];
    let ours = if copy {
        rest.starts_with('-')
    } else {
        rest.is_empty() || rest.starts_with("::")
    };
    ours.then_some(prefix)
}

/// Whether the stores named `store` are there: the crypto store's database, which holds
/// the device's keys (`{store}::matrix-sdk-crypto`). Without it, opening the stores
/// would make an empty crypto store, with new identity keys for an old device.
pub(crate) fn stores_exist(names: &[String], store: &str) -> bool {
    names.contains(&crypto_database(store))
}

/// The name of the crypto store's database of the stores named `store`.
pub(crate) fn crypto_database(store: &str) -> String {
    format!("{store}::matrix-sdk-crypto")
}

/// The databases of the state store of the stores named `store`, which has the send queue: its
/// own, and the one with the key of that. Opened without one of them, it would be made.
pub(crate) fn state_databases(store: &str) -> [String; 2] {
    [store.to_owned(), format!("{store}::matrix-sdk-state")]
}

/// The browser's name for opening a database at a lower version than its own.
pub(crate) const VERSION_ERROR: &str = "VersionError";

/// What the SDK's crypto store says when its database is of a schema newer than it knows
/// (`IndexeddbCryptoStoreError::SchemaTooNewError`).
const CRYPTO_SCHEMA_TOO_NEW: &str = "The schema version of the crypto store is too new";

/// Whether opening a store failed because one of its databases is of a newer version
/// than this build's, by the error's text anywhere in its chain: the browser's
/// `VersionError` as each store passes it on (`DomException {name} ({code}): {message}`,
/// also as a transaction's error), or the crypto store's own check. The browser's
/// `stores_newer` tells it by the SDK's types first; this is for what they leave out.
/// Only these words are looked for; the error's text goes nowhere.
pub(crate) fn written_by_newer(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut next = Some(err);
    while let Some(err) = next {
        let text = err.to_string();
        if text.contains(VERSION_ERROR) || text.contains(CRYPTO_SCHEMA_TOO_NEW) {
            return true;
        }
        next = err.source();
    }
    false
}

/// What a start deletes of the databases `names`, before any client opens one: ours that
/// nothing names. Where one of the stores kept cannot be told, only those of `logged_out`
/// ([`super::logged_out_stores`]).
pub(crate) fn start_deletes(kv: &dyn Kv, names: &[String], logged_out: &[String]) -> Vec<String> {
    match stores_kept(kv) {
        Some(keep) => unused_databases(names, &keep),
        None => databases_of(names, logged_out),
    }
}

/// The databases to delete at start, before any client opens one: ours that do not
/// belong to the stores in `keep` (the saved session's and those set aside,
/// [`stores_kept`]).
pub(crate) fn unused_databases(names: &[String], keep: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| store_of(name).is_some_and(|store| !keep.iter().any(|kept| kept == store)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
