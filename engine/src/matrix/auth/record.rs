//! The browser's saved session (docs/developers/WEB-PHASE-2.md §2, "Stores, session and login"):
//! the record `mr.session` in `localStorage`, the passphrase of its stores in
//! `mr.passphrase`, the names of the stores, and which IndexedDB databases are ours and
//! no longer in use.
//!
//! | File | Holds |
//! |---|---|
//! | `set_aside.rs` | sessions that a new login took the place of |
//! | `logged_out.rs` | a logout, and the stores that the next start has to delete |
//! | `databases.rs` | which of the browser's databases are ours, and which ones a start deletes |
//! | `login_again.rs` | what a login again does with the session it was for |
//! | `login_screen.rs` | the homeserver used last, and a note for the login screen |
//! | `event_cache.rs` | deleting the message cache alone |
//!
//! Here is the record itself: how it is read, written and removed, and what becomes of it when its
//! tokens are renewed or the server ends the session. Also the mark of the form it is kept in.
//!
//! Nothing here has a `Debug`: the record holds the tokens, and the rest names the
//! account, its device and its server.

mod databases;
mod event_cache;
mod logged_out;
mod login_again;
mod login_screen;
mod set_aside;

use databases::{is_store_prefix, store_of};
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::ruma::{OwnedDeviceId, OwnedUserId};
use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
use serde::{Deserialize, Serialize};

use super::kv::{Kv, Refused, Unreadable};
use super::{ReauthKind, ReauthTarget, format};

#[cfg(target_family = "wasm")]
pub(crate) use databases::{VERSION_ERROR, new_passphrase, new_store_prefix, written_by_newer};
pub(crate) use databases::{crypto_database, start_deletes, state_databases, stores_exist};
#[cfg(target_family = "wasm")]
pub(crate) use event_cache::{
    DeleteOutcome, EventCacheReset, event_cache_reset_databases, event_cache_reset_outcome,
    take_event_cache_reset,
};
#[cfg(test)]
pub(crate) use logged_out::logged_out_listed;
pub(crate) use logged_out::{
    LOGGED_OUT, LOGGED_OUT_MOST, drop_for_logout, forget_logged_out, logged_out_list,
    logged_out_stores,
};
#[cfg(target_family = "wasm")]
pub(crate) use logged_out::{note_logged_out, stores_of_user};
#[cfg(target_family = "wasm")]
pub(crate) use login_again::{Relogin, relogin};
#[cfg(target_family = "wasm")]
pub(crate) use login_screen::{keep_note_in, last_homeserver, remember_homeserver, take_note_from};
pub(crate) use set_aside::{NotSetAside, PREVIOUS_MOST, previous_keys, set_aside};
#[cfg(target_family = "wasm")]
pub(crate) use set_aside::{previous_of, remove_previous, unset_aside};

/// The record's name in `localStorage`.
pub(crate) const RECORD: &str = "mr.session";
/// The stores' passphrase's name in `localStorage`.
pub(crate) const PASSPHRASE: &str = "mr.passphrase";
/// Per-session random 32-byte key (hex) for keyed notification tags in `localStorage`.
pub(crate) const NOTICE_KEY: &str = "mr.notice_key";
/// The record's format. A record of another one (a newer build's) is kept, with its
/// stores, and the login screen says so.
pub(crate) const VERSION: u32 = 1;
/// matrix-rat's own mark of the form the page keeps its session and stores in
/// ([`format`]), in `localStorage`.
pub(crate) const FORMAT: &str = "mr.format";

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
    /// aside, whose 30 days are counted from it ([`super::old_logins`]). None in one that a build
    /// before 1.9.2 set aside, until it is dated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_aside_at: Option<u64>,
    /// Whether what waited in the send queue came back in a later session
    /// ([`super::old_logins::mark_queue_taken`]). `false` from the end of a session on, none where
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
        kv.set_of_login(RECORD, &text)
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
    kv.set_of_login(PASSPHRASE, passphrase)?;
    if let Err(refused) = record.write(kv) {
        match old {
            Some(old) => {
                let _ = kv.set_of_login(PASSPHRASE, &old);
            }
            None => kv.remove(PASSPHRASE),
        }
        return Err(refused);
    }
    Ok(())
}

/// Removes the record, the passphrase, and the notification tag key: the stores cannot
/// be read from here on, and the next start deletes them. Leaves
/// [`login_screen::LAST_HOMESERVER`] in place so the login screen prefills the previous
/// server URL after logout, the sessions set aside ([`remove_previous`]), and the mark of
/// their form ([`FORMAT`]).
pub(crate) fn remove(kv: &dyn Kv) {
    kv.remove(RECORD);
    kv.remove(PASSPHRASE);
    kv.remove(NOTICE_KEY);
}

#[cfg(test)]
mod tests;
