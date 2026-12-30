//! The browser's saved session (docs/developers/WEB-PHASE-2.md §2, "Stores, session and login"):
//! the record `mr.session` in `localStorage`, the passphrase of its stores in
//! `mr.passphrase`, the names of the stores, and which IndexedDB databases are ours and
//! no longer in use.
//!
//! Nothing here has a `Debug`: the record holds the tokens, and the rest names the
//! account, its device and its server.

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::ruma::{OwnedDeviceId, OwnedUserId};
use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
use serde::{Deserialize, Serialize};

use super::format;
use super::kv::{Kv, Refused, Unreadable};
use super::old_logins;
use super::{LOGGED_OUT_EXPIRED, LOGGED_OUT_UNTOLD, ReauthKind, ReauthTarget};

/// The record's name in `localStorage`.
pub(crate) const RECORD: &str = "mr.session";
/// The stores' passphrase's name in `localStorage`.
pub(crate) const PASSPHRASE: &str = "mr.passphrase";
/// Per-session random 32-byte key (hex) for keyed notification tags in `localStorage`.
pub(crate) const NOTICE_KEY: &str = "mr.notice_key";
/// The last homeserver URL that logged in successfully, kept in `localStorage` across
/// logouts so the login form prefills it instead of falling back to `matrix.org`. Stores
/// only the homeserver URL (never user, device, or tokens).
pub(crate) const LAST_HOMESERVER: &str = "mr.homeserver";
/// What the next start of this tab says on the login screen, in `sessionStorage`: a code
/// of [`NOTES`], never text (the page reloads after a logout).
pub(crate) const NOTE: &str = "mr.note";
/// The record's format. A record of another one (a newer build's) is kept, with its
/// stores, and the login screen says so.
pub(crate) const VERSION: u32 = 1;
/// matrix-rat's own mark of the form the page keeps its session and stores in
/// ([`format`]), in `localStorage`.
pub(crate) const FORMAT: &str = "mr.format";

/// Every store's name starts so (`mr-` and 24 hex digits), then the SDK's own
/// (`{prefix}`, `{prefix}::matrix-sdk-crypto`, …; a migration's copy
/// `backup-{prefix}-{time}`). Not the test build's `mrw-` (step 19).
const STORE_PREFIX: &str = "mr-";
/// Random bytes in a store's name: 24 hex digits.
pub(crate) const STORE_RANDOM: usize = 12;
/// Random bytes in a passphrase: 64 hex digits.
pub(crate) const PASSPHRASE_RANDOM: usize = 32;
const MIGRATION_COPY: &str = "backup-";

/// The saved session.
#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub version: u32,
    /// The homeserver's address, as the client had it.
    pub homeserver: String,
    /// The prefix of this login's stores.
    pub store: String,
    pub login: Login,
    pub user: String,
    pub device: String,
    /// None after a soft logout: the server no longer takes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// The server ended the session with `soft_logout`: the next start asks to log in
    /// again, keeping the device and the stores.
    #[serde(default, skip_serializing_if = "is_false")]
    pub soft_logout: bool,
    /// The server ended the session (its device is gone): the next start shows the login
    /// screen, as with no session, and the record stays, without tokens, with its
    /// stores and passphrase, until a login sets them aside or a logout deletes them
    /// ([`keep_ended`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ended: bool,
    /// When it was set aside ([`set_aside`]), in seconds since 1970: only in a session set
    /// aside, whose 30 days are counted from it ([`old_logins`]). None in one that a build
    /// before 1.9.2 set aside, until it is dated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_aside_at: Option<u64>,
    /// Whether what waited in the send queue came back in a later session
    /// ([`old_logins::mark_queue_taken`]). `false` from the end of a session on, none where
    /// an older build ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_taken: Option<bool>,
    /// The drafts in the store come back in a later session too: this build saw the session
    /// end, for good or until a login again (which may bring a new device, and set the store
    /// aside). An older build ended it otherwise: what became of its drafts nobody can tell.
    #[serde(default, skip_serializing_if = "is_false")]
    pub gives_drafts: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// How the session was logged in.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Login {
    Password,
    /// By the browser (OAuth 2.0). `client_id` is None once the account service did
    /// not come back with it: logging in again then registers anew.
    Oauth {
        issuer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tokens {
    pub access: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
}

impl From<SessionTokens> for Tokens {
    fn from(tokens: SessionTokens) -> Self {
        Self {
            access: tokens.access_token,
            refresh: tokens.refresh_token,
        }
    }
}

/// What `localStorage` holds under [`RECORD`].
// Its record is smaller in the browser, where the lint finds nothing.
#[cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::large_enum_variant,
        reason = "read, looked at and dropped again: never kept, nor many at a time"
    )
)]
pub(crate) enum Saved {
    None,
    Record(Record),
    /// Written by another version of matrix-rat: kept, with its stores.
    OtherVersion,
    /// Not a record that can be read: kept, with every store.
    Damaged,
}

impl Saved {
    /// The record's stores, which are in use; `None` when it is not known which are
    /// (another version's record, a damaged one): then no store is ours to delete.
    pub(crate) fn stores_in_use(&self) -> Option<Option<&str>> {
        match self {
            Self::None => Some(None),
            Self::Record(record) => Some(Some(record.store.as_str())),
            Self::OtherVersion | Self::Damaged => None,
        }
    }
}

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

/// The stores of sessions logged out here, which the next start deletes even where it
/// cannot tell every store it keeps (a damaged `mr.previous.<n>`): a JSON list of store
/// prefixes, at most [`LOGGED_OUT_MOST`].
pub(crate) const LOGGED_OUT: &str = "mr.logged_out";
pub(crate) const LOGGED_OUT_MOST: usize = 64;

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
        .set(&record_key, &record)
        .and_then(|()| match &passphrase {
            Some(passphrase) => kv.set(&passphrase_key, passphrase),
            None => Ok(()),
        });
    if written.is_err() {
        kv.remove(&record_key);
        kv.remove(&passphrase_key);
        return Err(NotSetAside::Refused);
    }
    Ok(Some(n))
}

/// The server ended the saved session: the record stays where it is, marked ended and
/// without its tokens (they are dead), with the passphrase, so that the next start keeps
/// its stores and shows the login screen, as the native session file does. A record
/// that cannot be read or written again is left as it is: nothing is removed here (the
/// start would then delete its stores). Whether it was written. (`whose`: the account and the
/// device. If another page has logged in here since, the record is not that session's any more.)
pub(crate) fn keep_ended(kv: &dyn Kv, whose: Option<(&str, &str)>) -> bool {
    let Saved::Record(mut record) = read(kv) else {
        return false;
    };
    if whose.is_some_and(|whose| whose != (&*record.user, &*record.device)) {
        return false;
    }
    record.mark_ended();
    // Smaller than before: it fits where the old one did.
    record.write(kv).is_ok()
}

/// The stores of the saved session, if that has ended and `passphrase` is theirs: else another
/// page has logged in here since. (On a new device, with stores of its own; or on the same one,
/// which goes on with these, and it is that page which writes them now.)
pub(crate) fn stores_of_ended(kv: &dyn Kv, passphrase: &str) -> Option<String> {
    let Saved::Record(saved) = read(kv) else {
        return None;
    };
    let its = kv.read(PASSPHRASE).ok()?.map(zeroize::Zeroizing::new)?;
    let ended = saved.ended || saved.needs_reauth();
    (ended && *its == *passphrase).then_some(saved.store)
}

/// Refreshed tokens of the running session (`user`, `device`) into its record
/// ([`Record::take_tokens`]). No record, or another session's: nothing to do (it was
/// logged out, or replaced). One that cannot be read or written now is an error, so
/// that the save is tried again and the user told.
pub(crate) fn save_refreshed(
    kv: &dyn Kv,
    user: &str,
    device: &str,
    tokens: Tokens,
    client_id: Option<&str>,
) -> Result<(), Refused> {
    match read(kv) {
        Saved::None => Ok(()),
        Saved::Record(mut saved) => {
            if saved.take_tokens(user, device, tokens, client_id) {
                saved.write(kv)?;
            }
            Ok(())
        }
        Saved::OtherVersion | Saved::Damaged => Err(Refused),
    }
}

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

/// The stores of sessions logged out here (or set aside long ago, [`old_logins`]) that the
/// start may delete: those that neither the saved session nor one set aside names. None
/// while one of these cannot be read: it may name any of them. One that is damaged, or
/// another version's, keeps those that its text names.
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

/// The databases of ours among `names` that belong to one of `stores`.
pub(crate) fn databases_of(names: &[String], stores: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| store_of(name).is_some_and(|store| stores.iter().any(|s| s == store)))
        .cloned()
        .collect()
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

/// What the page's mark says.
pub(crate) fn format_found(kv: &dyn Kv) -> format::Found {
    match kv.read(FORMAT) {
        Ok(text) => format::read(text.as_deref()),
        // Not known: nothing is decided by it, nor written over it (the record, read
        // the same way, holds the start).
        Err(Unreadable) => format::Found::Usable { due: false },
    }
}

/// Whether the page keeps anything a mark speaks for: a record, a passphrase, a session
/// set aside, or a database of ours among `names` (`None`: they could not be listed,
/// so perhaps). A newer build's mark over nothing of this is old news.
pub(crate) fn anything_kept(kv: &dyn Kv, names: Option<&[String]>) -> bool {
    // What cannot be read counts as there.
    kv.read(RECORD) != Ok(None)
        || kv.read(PASSPHRASE) != Ok(None)
        || (1..=PREVIOUS_MOST).any(|n| {
            let (record, passphrase) = previous_keys(n);
            kv.read(&record) != Ok(None) || kv.read(&passphrase) != Ok(None)
        })
        || names.is_none_or(|names| names.iter().any(|name| store_of(name).is_some()))
}

/// After a good open (a restore, a login): this build's mark, unless it is there. A
/// newer one is only met here when it speaks for nothing (a start stops at one that
/// does, and offers no login), so it is written over. Best effort: without it, an
/// older build is only as careful as before.
pub(crate) fn mark_format(kv: &dyn Kv) {
    if format_found(kv) != (format::Found::Usable { due: false }) {
        let _ = kv.set(FORMAT, &format::mark());
    }
}

/// Reads the record. One the browser would not let be read is taken as damaged: kept,
/// with its stores, and the start held.
pub(crate) fn read(kv: &dyn Kv) -> Saved {
    match kv.read(RECORD) {
        Ok(Some(text)) => parse(&text),
        Ok(None) => Saved::None,
        // Never "no session": that would let the start delete its stores.
        Err(Unreadable) => Saved::Damaged,
    }
}

/// The record in `text`, if it is one this build can use.
pub(crate) fn parse(text: &str) -> Saved {
    #[derive(Deserialize)]
    struct Format {
        version: Option<u32>,
    }
    match serde_json::from_str::<Format>(text) {
        Ok(Format {
            version: Some(VERSION),
        }) => {}
        Ok(Format {
            version: Some(_), ..
        }) => return Saved::OtherVersion,
        Ok(Format { version: None }) | Err(_) => return Saved::Damaged,
    }
    match serde_json::from_str::<Record>(text) {
        Ok(record) if record.is_sound() => Saved::Record(record),
        Ok(_) | Err(_) => Saved::Damaged,
    }
}

impl Record {
    pub(crate) fn new(
        homeserver: String,
        store: String,
        login: Login,
        user: String,
        device: String,
        tokens: Tokens,
    ) -> Self {
        Self {
            version: VERSION,
            homeserver,
            store,
            login,
            user,
            device,
            tokens: Some(tokens),
            soft_logout: false,
            ended: false,
            set_aside_at: None,
            queue_taken: None,
            gives_drafts: false,
        }
    }

    /// What a record must hold to be used: our store, an account and a device, and a
    /// client id with the tokens of a login by the browser.
    fn is_sound(&self) -> bool {
        is_store_prefix(&self.store)
            && url::Url::parse(&self.homeserver).is_ok()
            && OwnedUserId::try_from(self.user.as_str()).is_ok()
            && !self.device.is_empty()
            && match &self.login {
                Login::Password => true,
                Login::Oauth { client_id, .. } => client_id.is_some() || self.tokens.is_none(),
            }
    }

    /// Whether the next start asks to log in again rather than restore.
    pub(crate) fn needs_reauth(&self) -> bool {
        self.soft_logout || self.tokens.is_none()
    }

    /// What logging in again keeps: the server, the account, the device and the kind
    /// of login, with its client id.
    pub(crate) fn target(&self) -> ReauthTarget {
        let (kind, client_id) = match &self.login {
            Login::Password => (ReauthKind::Password, None),
            Login::Oauth { client_id, .. } => (ReauthKind::Browser, client_id.clone()),
        };
        ReauthTarget {
            homeserver: self.homeserver.clone(),
            user_id: self.user.clone(),
            device_id: self.device.clone(),
            kind,
            client_id,
        }
    }

    /// The session to restore, if the record has its tokens.
    pub(crate) fn auth_session(&self) -> Option<AuthSession> {
        let tokens = self.tokens.as_ref()?;
        let meta = SessionMeta {
            user_id: OwnedUserId::try_from(self.user.as_str()).ok()?,
            device_id: OwnedDeviceId::from(self.device.as_str()),
        };
        let tokens = SessionTokens {
            access_token: tokens.access.clone(),
            refresh_token: tokens.refresh.clone(),
        };
        Some(match &self.login {
            Login::Password => AuthSession::Matrix(MatrixSession { meta, tokens }),
            Login::Oauth { client_id, .. } => AuthSession::OAuth(Box::new(OAuthSession {
                client_id: ClientId::new(client_id.clone()?),
                user: UserSession { meta, tokens },
            })),
        })
    }

    /// A soft logout: the tokens go, the mark stays until the next login.
    pub(crate) fn mark_soft_logout(&mut self) {
        self.soft_logout = true;
        self.tokens = None;
        self.gives_drafts = true;
    }

    /// The server ended the session: see [`Record::ended`].
    pub(crate) fn mark_ended(&mut self) {
        self.ended = true;
        self.soft_logout = false;
        self.tokens = None;
        self.queue_taken = Some(false);
        self.gives_drafts = true;
    }

    /// Refreshed tokens (or a renewed login's) of this session's account and device;
    /// whether they were this session's. A login by the browser's take its client id
    /// (`client_id`, the running client's): tokens are never kept without one, which
    /// could not refresh them. A session the server ended takes none: its device is
    /// gone, and tokens saved late (a save tried again) would only be dead ones.
    pub(crate) fn take_tokens(
        &mut self,
        user: &str,
        device: &str,
        tokens: Tokens,
        client_id: Option<&str>,
    ) -> bool {
        if self.ended || self.user != user || self.device != device {
            return false;
        }
        if let Login::Oauth {
            client_id: kept, ..
        } = &mut self.login
        {
            match client_id {
                Some(running) => *kept = Some(running.to_owned()),
                None if kept.is_none() => return false,
                None => {}
            }
        }
        self.tokens = Some(tokens);
        self.soft_logout = false;
        self.gives_drafts = false;
        true
    }

    /// The account service did not come back with this client id: logging in again
    /// registers anew rather than use it. Only while the record waits for that login
    /// again: a session that is running (renewed meanwhile, in another page) keeps its
    /// client id and its tokens.
    pub(crate) fn drop_client_id(&mut self, dropped: &str) -> bool {
        if !self.needs_reauth() {
            return false;
        }
        match &mut self.login {
            Login::Oauth { client_id, .. } if client_id.as_deref() == Some(dropped) => {
                *client_id = None;
                // Without a client id the tokens cannot be refreshed: logging in again.
                self.tokens = None;
                true
            }
            Login::Password | Login::Oauth { .. } => false,
        }
    }

    pub(crate) fn write(&self, kv: &dyn Kv) -> Result<(), Refused> {
        let text = serde_json::to_string(self).map_err(|_| Refused)?;
        kv.set(RECORD, &text)
    }
}

/// Keeps a new login's record with the passphrase of its new stores: both, or neither.
/// The passphrase is written first; if the record then cannot be, the old passphrase
/// is put back, so that the old record is never paired with the new stores' key (nor
/// the new record with the old one).
pub(crate) fn write_new(kv: &dyn Kv, record: &Record, passphrase: &str) -> Result<(), Refused> {
    // One that cannot be read could not be put back: nothing is written over it.
    let old = kv
        .read(PASSPHRASE)
        .map_err(|Unreadable| Refused)?
        .map(zeroize::Zeroizing::new);
    kv.set(PASSPHRASE, passphrase)?;
    if let Err(refused) = record.write(kv) {
        match old {
            Some(old) => {
                let _ = kv.set(PASSPHRASE, &old);
            }
            None => kv.remove(PASSPHRASE),
        }
        return Err(refused);
    }
    Ok(())
}

/// Removes the record, the passphrase, and the notification tag key: the stores cannot
/// be read from here on, and the next start deletes them. Leaves [`LAST_HOMESERVER`] in
/// place so the login screen prefills the previous server URL after logout, the
/// sessions set aside ([`remove_previous`]), and the mark of their form ([`FORMAT`]).
pub(crate) fn remove(kv: &dyn Kv) {
    kv.remove(RECORD);
    kv.remove(PASSPHRASE);
    kv.remove(NOTICE_KEY);
}

/// Maximum character length remembered in [`LAST_HOMESERVER`].
const MAX_HOMESERVER_CHARS: usize = 256;

/// Whether `value` is a clean, bounded homeserver input (either a bare server name like
/// `matrix.org` / `localhost:6167` or an `http`/`https` URL without userinfo, query,
/// fragment, whitespace, or control/format characters), matching what the login form accepts.
fn valid_homeserver(value: &str) -> bool {
    if value.is_empty() || value.chars().count() > MAX_HOMESERVER_CHARS {
        return false;
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if crate::text::sanitize_line(value) != value {
        return false;
    }
    if value.contains("://") {
        url::Url::parse(value).ok().is_some_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https")
                && parsed.has_host()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
        })
    } else {
        if value.contains(['/', '?', '#', '@']) {
            return false;
        }
        url::Url::parse(&format!("https://{value}"))
            .ok()
            .is_some_and(|parsed| {
                parsed.has_host()
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
                    && parsed.path() == "/"
                    && parsed.query().is_none()
                    && parsed.fragment().is_none()
            })
    }
}

/// Remembers what the user typed in the Homeserver field after a successful login
/// (trimmed, control characters removed, one trailing `/` stripped from bare names,
/// <= 256 chars; only the homeserver address, never the username, device, or tokens).
pub(crate) fn remember_homeserver(kv: &dyn Kv, homeserver: &str) {
    let cleaned: String = homeserver
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let cleaned = cleaned.trim();
    let cleaned = if cleaned.contains("://") {
        cleaned
    } else {
        cleaned.strip_suffix('/').unwrap_or(cleaned)
    };
    if valid_homeserver(cleaned) {
        let _ = kv.set(LAST_HOMESERVER, cleaned);
    }
}

/// Reads the last homeserver address remembered after a successful login, refusing any
/// empty, overlong, malformed, or control-character-bearing value.
pub(crate) fn last_homeserver(kv: &dyn Kv) -> Option<String> {
    kv.get(LAST_HOMESERVER).filter(|raw| valid_homeserver(raw))
}

/// The notes a start may say after the page reloaded itself, by their codes in
/// [`NOTE`]: only these texts go over, never other text.
const NOTES: [(&str, &str); 2] = [
    ("logged-out-untold", LOGGED_OUT_UNTOLD),
    ("logged-out-expired", LOGGED_OUT_EXPIRED),
];

/// The code under which `note` is kept for the next start, if it is one of [`NOTES`].
pub(crate) fn note_code(note: &str) -> Option<&'static str> {
    NOTES
        .into_iter()
        .find(|(_, text)| *text == note)
        .map(|(code, _)| code)
}

/// The note a code kept for the next start stands for; nothing for any other value.
pub(crate) fn note_text(code: &str) -> Option<&'static str> {
    NOTES
        .into_iter()
        .find(|(known, _)| *known == code)
        .map(|(_, text)| text)
}

/// Stores `note` in `sessionStorage` under [`NOTE`] as a closed enum code when it is one
/// of [`NOTES`]; any other text is ignored.
pub(crate) fn keep_note_in(session: &dyn Kv, note: &str) {
    if let Some(code) = note_code(note) {
        let _ = session.set(NOTE, code);
    }
}

/// Consumes and removes [`NOTE`] from `sessionStorage` once, translating only known codes
/// so a reload or bfcache restore never replays a stale or arbitrary note.
pub(crate) fn take_note_from(session: &dyn Kv) -> Option<&'static str> {
    let code = session.get(NOTE)?;
    session.remove(NOTE);
    note_text(&code)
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
fn is_store_prefix(name: &str) -> bool {
    name.strip_prefix(STORE_PREFIX).is_some_and(|random| {
        random.len() == STORE_RANDOM * 2
            && random
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// The store a database of ours belongs to (its prefix), or None for one that is not
/// ours.
fn store_of(database: &str) -> Option<&str> {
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

/// What a login again does with the session it was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relogin {
    /// The same account and device, with their record, stores and passphrase: they stay.
    Keep,
    /// Another device of the account: a new login, with new stores.
    Fresh,
    /// Another account: not used, and nothing here changes; its tokens go back
    /// ([`Relogin::ends`]).
    OtherAccount,
    /// The same device without its stores, their passphrase or its record: not used
    /// (new stores would give an old device new keys); its tokens go back.
    StoresGone,
    /// The saved session is another version's, damaged, or another session's: nothing
    /// is written over it; the tokens go back ([`Relogin::ends`]).
    NotKept,
}

impl Relogin {
    /// Whether the login again, for `target` and come back as `new` (account and device),
    /// is ended on the server when it is not used: its tokens go back, and its device goes
    /// with them. Never the device it was for, whose keys may well be here.
    pub(crate) fn ends(self, target: (&str, &str), new: (&str, &str)) -> bool {
        match self {
            // The one exception, on purpose: the keys of that device are gone, and it would
            // stay in the account's list with nobody to use it.
            Self::StoresGone => true,
            Self::Keep | Self::Fresh | Self::OtherAccount | Self::NotKept => {
                !super::renews(target, new)
            }
        }
    }
}

/// The one rule of every login again (by password or by the browser): `saved` is what
/// the storage holds now, `target` the account and device the login again was for,
/// `new` the ones the server confirmed, and `stores` whether the saved session's
/// stores and their passphrase are there. A store is only ever used for the device it
/// was made for.
pub(crate) fn relogin(
    saved: &Saved,
    target: (&str, &str),
    new: (&str, &str),
    stores: bool,
) -> Relogin {
    let same_device = new == target;
    match saved {
        Saved::OtherVersion | Saved::Damaged => Relogin::NotKept,
        Saved::Record(record) if (record.user.as_str(), record.device.as_str()) != target => {
            Relogin::NotKept
        }
        Saved::Record(_) | Saved::None if !super::same_account(target.0, new.0) => {
            Relogin::OtherAccount
        }
        Saved::Record(_) if same_device && stores => Relogin::Keep,
        Saved::Record(_) | Saved::None if same_device => Relogin::StoresGone,
        Saved::Record(_) | Saved::None => Relogin::Fresh,
    }
}

/// What a start deletes of the databases `names`, before any client opens one: ours that
/// nothing names. Where one of the stores kept cannot be told, only those of `logged_out`
/// ([`logged_out_stores`]).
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

/// Exact IndexedDB suffix created by `matrix-sdk-indexeddb`'s
/// `IndexeddbEventCacheStoreBuilder::with_prefix(store)` (`DEFAULT_DATABASE_NAME = "event_cache"`).
pub(crate) const EVENT_CACHE_SUFFIX: &str = "::event_cache";

/// Returns ONLY the event-cache IndexedDB database name (`{store}::event_cache`) for a
/// valid `mr-<24hex>` store prefix — NEVER crypto, state, media, or session keys (`A1-7`).
pub(crate) fn event_cache_database(store: &str) -> Option<String> {
    is_store_prefix(store).then(|| format!("{store}{EVENT_CACHE_SUFFIX}"))
}

/// Exact delete set for a message-cache reset: at most one database (`{store}::event_cache`).
pub(crate) fn event_cache_reset_databases(store: &str) -> Vec<String> {
    event_cache_database(store).into_iter().collect()
}

/// Outcome of a time-bounded IndexedDB database delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteOutcome {
    Deleted,
    Blocked,
    Unsupported,
    ProbeTimedOut,
    Failed,
    TimedOut,
}

/// Maps a startup event-cache reset reason and its real delete outcome to `(console_kind,
/// user_notice)`: never reports `"reset"` when the delete was skipped, blocked, timed out,
/// or failed.
pub(crate) fn event_cache_reset_outcome(
    reason: EventCacheReset,
    outcome: DeleteOutcome,
) -> (&'static str, &'static str) {
    match outcome {
        DeleteOutcome::Deleted => match reason {
            EventCacheReset::CrashLoop => (
                "message cache reset after repeated crash",
                "Message cache was reset after repeated crashes; login and encryption keys were kept.",
            ),
            EventCacheReset::Requested => (
                "message cache reset as requested",
                "Message cache was reset; login and encryption keys were kept.",
            ),
        },
        DeleteOutcome::Blocked => (
            "message cache reset skipped: another tab holds the cache open",
            "Couldn't reset the message cache while another tab uses it.",
        ),
        DeleteOutcome::Unsupported => (
            "message cache reset skipped: Web Locks unavailable",
            "Message cache reset cannot be done in this browser; close other matrix-rat tabs or clear site data instead.",
        ),
        DeleteOutcome::ProbeTimedOut => (
            "message cache reset skipped: could not check other tabs",
            "Could not check whether another tab uses the message cache; close other matrix-rat tabs and try again.",
        ),
        DeleteOutcome::TimedOut => (
            "message cache reset timed out",
            "Couldn't reset the message cache in time.",
        ),
        DeleteOutcome::Failed => (
            "message cache reset failed",
            "Couldn't reset the message cache.",
        ),
    }
}

/// Why startup is resetting `{store}::event_cache` before opening IndexedDB (`A1-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventCacheReset {
    /// User clicked "Reload & reset message cache" (`mr.reset_event_cache = "1"`).
    Requested,
    /// Two or more crashes occurred within 60 seconds (`mr.crash_loop`).
    CrashLoop,
}

/// Inspects `sessionStorage` (`mr.reset_event_cache` and `mr.crash_loop`) once on startup.
/// Consumes and clears both keys when a reset triggers so the reset never loops; keeps a
/// single recent crash timestamp intact so a second crash within 60 s triggers on reload,
/// and sweeps stale or corrupt values cleanly (`A1-7`).
pub(crate) fn take_event_cache_reset(
    session: &dyn Kv,
    now_secs: Option<u64>,
) -> Option<EventCacheReset> {
    let requested = session.get(crate::crash::RESET_EVENT_CACHE_KEY);
    if requested.as_deref() == Some("1") {
        session.remove(crate::crash::RESET_EVENT_CACHE_KEY);
        session.remove(crate::crash::CRASH_LOOP_KEY);
        return Some(EventCacheReset::Requested);
    }
    if requested.is_some() {
        session.remove(crate::crash::RESET_EVENT_CACHE_KEY);
    }
    let loop_raw = session.get(crate::crash::CRASH_LOOP_KEY);
    let now = now_secs?;
    if crate::crash::is_rapid_crash_loop(loop_raw.as_deref(), now) {
        session.remove(crate::crash::CRASH_LOOP_KEY);
        return Some(EventCacheReset::CrashLoop);
    }
    if loop_raw.is_some() && !crate::crash::is_recent_crash_loop_entry(loop_raw.as_deref(), now) {
        session.remove(crate::crash::CRASH_LOOP_KEY);
    }
    None
}

#[cfg(test)]
mod tests;
