//! What a login is to the worker, whatever keeps it: the session it holds while it
//! runs, how a restore and a renewed login end, and what a soft logout keeps for the
//! next login, and where the store's passphrase is kept. On this system
//! [`super::session`] logs in and keeps the session on disk, and [`super::keyring`]
//! keeps the passphrase; in the browser `browser` does both, with the record and the
//! stores in the page's storage (docs/developers/WEB-PHASE-2.md §2, "Stores, session and login").
//! The browser's pure parts (the record, OAuth's pieces, the storage they are kept in)
//! are built natively too, for their tests.

use matrix_sdk::Client;
use matrix_sdk::ruma::UserId;
use serde::{Deserialize, Serialize};

#[cfg(not(target_family = "wasm"))]
use super::keyring::KeyringKey;

#[cfg(target_family = "wasm")]
pub(super) mod browser;
pub(super) mod format;
#[cfg(any(target_family = "wasm", test))]
mod kv;
#[cfg(any(target_family = "wasm", test))]
mod leftovers;
#[cfg(any(target_family = "wasm", test))]
mod oauth;
#[cfg(any(target_family = "wasm", test))]
pub(super) mod old_logins;
#[cfg(target_family = "wasm")]
mod page;
#[cfg(any(target_family = "wasm", test))]
mod record;

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Whether `url` names this machine, by any of the names it has everywhere. (More than
/// [`is_loopback`], where plain http is let through: this is to keep a login out.)
#[cfg(not(target_family = "wasm"))]
pub(crate) fn names_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_loopback() || ip.is_unspecified())
        }
        None => false,
    }
}

/// The homeserver gets the access token, and the page that approves a login the
/// password: https, or http only on this machine.
pub(crate) fn https_or_loopback(url: &url::Url) -> bool {
    url.scheme() == "https" || (url.scheme() == "http" && url.host_str().is_some_and(is_loopback))
}

/// Where the session of a login by password is from now on: at the address its answer names
/// (`well_known`), as the SDK's own login has it, if the access token may go there
/// ([`https_or_loopback`]), else at `asked`, where the login went.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn address_after_login(named: Option<&str>, asked: url::Url) -> url::Url {
    named
        .and_then(|named| url::Url::parse(named).ok())
        .filter(https_or_loopback)
        .unwrap_or(asked)
}

/// How an account service is told the address on this machine that a login comes back to:
/// without its port. The service has to take any port at the login itself (Matrix
/// client-server API, "Redirect URI validation"), and some refuse one here.
pub(crate) fn registered_loopback(redirect: &url::Url) -> url::Url {
    let mut registered = redirect.clone();
    // It fails only for an address that can have no port, and so has none.
    let _ = registered.set_port(None);
    registered
}

/// Said by the login screen after a logout the server did not hear of.
pub(crate) const LOGGED_OUT_UNTOLD: &str = "Logged out here. The server could not be told, so \
     the session may still be listed on your account.";
/// Said by the login screen after "Log out" on the re-authenticate form: the session had
/// expired, so there was no token to tell the server with.
pub(crate) const LOGGED_OUT_EXPIRED: &str = "Logged out here. The session had expired, so its \
     device may still be listed on your account.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecretStoreMode {
    /// Use the OS secret service when it answers quickly (not over SSH); fall back to the
    /// session file otherwise.
    Auto,
    /// Require the OS secret service; refuse to fall back to storing the passphrase in
    /// `session.json`.
    Keyring,
    /// Store the passphrase directly in `session.json` (`0600`). The default: a
    /// passphrase that has moved into the keyring is out of reach whenever the app is
    /// started without the desktop session (over SSH, on a console), and the account
    /// then cannot be opened there. Moving it is for the user to decide.
    #[default]
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReauthKind {
    Password,
    Browser,
}

/// Identity and auth kind preserved across a soft logout so logging in again keeps the same
/// device and local encrypted store.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReauthTarget {
    pub homeserver: String,
    pub user_id: String,
    pub device_id: String,
    pub kind: ReauthKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// Hand-written: the server, the account and the device stay out of logs.
impl std::fmt::Debug for ReauthTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReauthTarget")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl ReauthTarget {
    pub fn keyring_key(&self, profile: &str) -> KeyringKey {
        KeyringKey::new(profile, &self.user_id, &self.device_id)
    }
}

/// Live session state kept by the Matrix worker while running.
pub struct ActiveSession {
    pub client: Client,
    pub passphrase: String,
    pub in_keyring: bool,
    /// The profile part of the name of the keyring entry with the passphrase, where it
    /// is not the profile's own (a store set aside and moved back by hand): what saves
    /// of the session name, without reading the session file again.
    pub keyring_profile: Option<String>,
    /// The way to the crypto store of `client`, which holds it open no longer than the
    /// client does.
    pub crypto: super::crypto_handle::CryptoHandle,
    pub target: ReauthTarget,
}

pub enum RestoreOutcome {
    /// No saved session exists yet.
    NoSession,
    /// Saved session restored cleanly.
    Restored(ActiveSession),
    /// Server soft-logged-out (or saved `soft_logout` marker); prompt re-auth against the
    /// same device and store. `reason`: what the login screen says, when not the usual
    /// (the browser's: a login by the browser that did not finish).
    NeedReauth {
        target: ReauthTarget,
        passphrase: String,
        in_keyring: bool,
        /// The profile part of the name of the keyring entry with the passphrase, where
        /// the session file names one that is not the profile's own (see
        /// [`ActiveSession::keyring_profile`]): the login again keeps it, without reading
        /// the session file again.
        keyring_profile: Option<String>,
        reason: Option<String>,
    },
    /// The saved session cannot be opened safely right now; the saved session and its
    /// stores have been kept untouched. This is not the session's end: nothing of it is
    /// tidied away, and the login screen offers to try again first.
    Blocked(Blocked),
    /// The browser's: no saved session to open, and something to say on the login screen
    /// (a login by the browser that did not come back, a logout's note, no storage).
    #[cfg(target_family = "wasm")]
    Note(String),
    /// The browser's: the answer to a login by the browser came back and the login is
    /// done, with a new device's note for the user when there is one (as after
    /// `reauth_browser` natively).
    #[cfg(target_family = "wasm")]
    LoggedIn {
        session: ActiveSession,
        notice: Option<String>,
    },
    /// A saved session restored, with `notice` for the user when there is one. In the
    /// browser: past something to say (an answer that was not for this tab). On this
    /// system: after its caches would not open and were set aside.
    Running {
        session: ActiveSession,
        notice: Option<String>,
    },
}

/// Why a saved session could not be opened, as far as what comes next goes: what the
/// login screen offers, and how `serve` ends ([`Hold::passing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The keyring is locked, cannot be reached, or holds no entry for the session:
    /// unlocking it (or starting again later) may be all it takes.
    Keyring,
    /// A file or the stores could not be read just now (the disk, the browser's storage).
    Unreadable,
    /// The saved session cannot be used as it is (damaged, or its stores are gone): a
    /// login, as a new device, is the way on.
    Unusable,
    /// Written by a newer matrix-rat: this build changes nothing of it, and offers no
    /// login (which would set it aside).
    Newer,
}

impl Hold {
    /// Whether it may pass by itself (a keyring unlocked after boot, a disk that comes
    /// back): `serve` then ends as a temporary failure, to be started again.
    pub fn passing(self) -> bool {
        matches!(self, Self::Keyring | Self::Unreadable)
    }

    /// What `serve` says of it: fixed words, which name no file, account or error text.
    pub fn cause(self) -> &'static str {
        match self {
            // A keyring not unlocked yet can look empty: so it is said, and `serve`
            // tries again (75) rather than wait for a person.
            Self::Keyring => {
                "the system keyring is locked, cannot be reached, or holds no entry for the \
                 session"
            }
            Self::Unreadable => "the saved session or the local stores could not be read",
            Self::Unusable => "the saved session cannot be used (damaged, or its stores are gone)",
            Self::Newer => "the saved session was written by a newer matrix-rat",
        }
    }
}

/// A restore that could not open the saved session: why (for what comes next), and what
/// the login screen says.
pub struct Blocked {
    pub hold: Hold,
    pub reason: String,
}

impl Blocked {
    pub fn new(hold: Hold, reason: impl Into<String>) -> Self {
        Self {
            hold,
            reason: reason.into(),
        }
    }
}

/// Hand-written: the reason can quote an error's text.
impl std::fmt::Debug for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blocked")
            .field("hold", &self.hold)
            .finish_non_exhaustive()
    }
}

pub struct ReauthOutcome {
    pub session: ActiveSession,
    pub kept_device: bool,
}

/// Whether a login again came back as the account of the session it is for, `expected`:
/// the whole ids, server and all.
pub(super) fn same_account(expected: &str, actual: &str) -> bool {
    match (UserId::parse(expected), UserId::parse(actual)) {
        (Ok(expected), Ok(actual)) => expected == actual,
        _ => false,
    }
}

/// Whether the session of `new` (user and device) may be the one a login again was for,
/// `target`, so that logging it out could delete the device whose keys are here. The case
/// of the user id does not count: a device too many in the list is the smaller harm.
pub(super) fn renews(target: (&str, &str), new: (&str, &str)) -> bool {
    target.1 == new.1 && target.0.eq_ignore_ascii_case(new.0)
}

/// A user id as the login screen names it: it can be 255 bytes long, and the form is as
/// narrow as a phone.
pub(super) fn shown_account(id: &str) -> String {
    crate::text::truncate(&crate::text::sanitize_line(id), 40)
}

/// Said on the form of a login again that came back as `actual`, not as `expected`, whose
/// session it is for. That form has a button "Log out".
pub(super) fn other_account(expected: &str, actual: &str) -> String {
    format!(
        "You logged in as {}, but this session is {}'s. Log in as that account (if your browser \
         picks the other, sign out there first), or choose \"Log out\" to use another one.",
        shown_account(actual),
        shown_account(expected)
    )
}

/// The same where the session is gone meanwhile (another tab logged it out): the ordinary
/// login screen opens.
#[cfg(any(target_family = "wasm", test))]
pub(super) fn other_account_without_session(expected: &str, actual: &str) -> String {
    format!(
        "You logged in as {}, but this login was for {}. Log in again as the one you want.",
        shown_account(actual),
        shown_account(expected)
    )
}

/// The native session's (the browser's has `record::relogin`).
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReauthDecision {
    KeepStore,
    /// The login is not kept, and nothing here changes.
    OtherAccount,
    /// `reason` is for the log, so it names no user and no device.
    ReplaceStore {
        reason: &'static str,
    },
}

/// Pure identity verification for re-authentication: another account's login is not kept,
/// and the existing store is only reused when both `user_id` and `device_id` match exactly
/// and `<data>/store` still exists.
#[cfg(not(target_family = "wasm"))]
pub fn verify_reauth_identity(
    expected_user_id: &str,
    expected_device_id: &str,
    actual_user_id: Option<&str>,
    actual_device_id: Option<&str>,
    store_exists: bool,
) -> ReauthDecision {
    if !actual_user_id.is_some_and(|actual| same_account(expected_user_id, actual)) {
        return ReauthDecision::OtherAccount;
    }
    if actual_device_id != Some(expected_device_id) {
        return ReauthDecision::ReplaceStore {
            reason: "server issued a new device ID",
        };
    }
    if !store_exists {
        return ReauthDecision::ReplaceStore {
            reason: "local store no longer exists",
        };
    }
    ReauthDecision::KeepStore
}

/// Rejects obvious typos in a typed homeserver address before hitting the network,
/// without echoing the address itself.
pub(crate) fn homeserver_syntax_error(raw: &str) -> Option<&'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.chars().any(char::is_whitespace) {
        return Some("That does not look like a homeserver address (remove spaces).");
    }
    if s.contains(":/") {
        let has_http = s
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || s.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://"));
        if !has_http {
            return Some(
                "That does not look like a homeserver address (check http:// or https://).",
            );
        }
        let Ok(url) = url::Url::parse(s) else {
            return Some("That does not look like a homeserver address.");
        };
        if url.host_str().is_none_or(str::is_empty) {
            return Some("That does not look like a homeserver address.");
        }
        return None;
    }
    if matrix_sdk::sanitize_server_name(s).is_err() {
        return Some("That does not look like a homeserver address (for example, matrix.org).");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homeserver_syntax_error_catches_typos_and_accepts_valid_addresses() {
        for bad in [
            "htp:/",
            "htp://example.org",
            "https:/example.org",
            "http:/example.org",
            "ftp://example.org",
            "https://",
            "bad host",
            "foo:bar",
            "htp:",
            "example.org/path",
        ] {
            assert!(
                homeserver_syntax_error(bad).is_some(),
                "expected syntax error for {bad:?}"
            );
        }
        for ok in [
            "",
            "matrix.org",
            "matrix.org/",
            "example.org:8448",
            "example.org:8448/",
            "localhost:6167",
            "127.0.0.1:6167",
            "[::1]:8448",
            "https://example.org",
            "http://127.0.0.1:6167",
            "HTTPS://example.org",
        ] {
            assert_eq!(homeserver_syntax_error(ok), None, "{ok:?}");
        }
    }

    /// The access token goes there from then on: never to an address where anybody on the
    /// way could read it. Such an answer does not cost the user the login.
    #[test]
    fn a_login_goes_on_where_its_answer_says_only_if_its_token_may_go_there() {
        let asked = url::Url::parse("https://matrix.example.org/").unwrap();
        let goes_to = |named: Option<&str>| address_after_login(named, asked.clone()).to_string();
        for named in ["https://other.example.org/", "http://localhost:8008/"] {
            assert_eq!(goes_to(Some(named)), named);
        }
        for named in [
            None,
            Some("http://other.example.org/"),
            Some("http://192.168.1.20:8008/"),
            Some("ftp://other.example.org/"),
            Some("file:///tmp/other"),
            Some("other.example.org"),
            Some(""),
        ] {
            assert_eq!(goes_to(named), asked.as_str(), "{named:?}");
        }
    }
}
