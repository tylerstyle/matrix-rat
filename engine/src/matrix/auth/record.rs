//! The browser's saved session (docs/WEB-PHASE-2.md §2, "Stores, session and login"):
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

use super::kv::{Kv, Refused};
use super::{ReauthKind, ReauthTarget};

/// The record's name in `localStorage`.
pub(crate) const RECORD: &str = "mr.session";
/// The stores' passphrase's name in `localStorage`.
pub(crate) const PASSPHRASE: &str = "mr.passphrase";
/// The record's format. A record of another one (a newer build's) is kept, with its
/// stores, and the login screen says so.
pub(crate) const VERSION: u32 = 1;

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

/// Reads the record.
pub(crate) fn read(kv: &dyn Kv) -> Saved {
    kv.get(RECORD).map_or(Saved::None, |text| parse(&text))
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
    }

    /// Refreshed tokens (or a renewed login's) of this session's account and device;
    /// whether they were this session's.
    pub(crate) fn take_tokens(&mut self, user: &str, device: &str, tokens: Tokens) -> bool {
        if self.user != user || self.device != device {
            return false;
        }
        self.tokens = Some(tokens);
        self.soft_logout = false;
        true
    }

    /// The account service did not come back with this client id: logging in again
    /// registers anew rather than use it.
    pub(crate) fn drop_client_id(&mut self, dropped: &str) -> bool {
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

/// Removes the record and the passphrase: the stores cannot be read from here on, and
/// the next start deletes them.
pub(crate) fn remove(kv: &dyn Kv) {
    kv.remove(RECORD);
    kv.remove(PASSPHRASE);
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

/// The databases to delete at start, before any client opens one: ours that do not
/// belong to the saved session's stores (`keep`; None when there is no session).
pub(crate) fn unused_databases(names: &[String], keep: Option<&str>) -> Vec<String> {
    names
        .iter()
        .filter(|name| store_of(name).is_some_and(|store| Some(store) != keep))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::kv::MemoryKv;
    use super::*;

    const STORE: &str = "mr-00112233445566778899aabb";
    const OTHER: &str = "mr-ffeeddccbbaa998877665544";

    fn tokens(access: &str) -> Tokens {
        Tokens {
            access: access.to_owned(),
            refresh: Some(format!("{access}-refresh")),
        }
    }

    fn oauth_record() -> Record {
        Record::new(
            "https://matrix.example.org/".to_owned(),
            STORE.to_owned(),
            Login::Oauth {
                issuer: "https://account.example.org/".to_owned(),
                client_id: Some("01CLIENT".to_owned()),
            },
            "@alice:example.org".to_owned(),
            "DEVICEA".to_owned(),
            tokens("at1"),
        )
    }

    fn read_back(kv: &MemoryKv) -> Record {
        match read(kv) {
            Saved::Record(record) => record,
            Saved::None | Saved::OtherVersion | Saved::Damaged => panic!("no record"),
        }
    }

    #[test]
    fn the_record_comes_back_as_written() {
        let kv = MemoryKv::default();
        assert!(matches!(read(&kv), Saved::None));
        oauth_record().write(&kv).unwrap();
        let back = read_back(&kv);
        assert_eq!(back.version, VERSION);
        assert_eq!(back.homeserver, "https://matrix.example.org/");
        assert_eq!(back.store, STORE);
        assert!(
            back.login
                == Login::Oauth {
                    issuer: "https://account.example.org/".to_owned(),
                    client_id: Some("01CLIENT".to_owned()),
                }
        );
        assert_eq!(back.user, "@alice:example.org");
        assert_eq!(back.device, "DEVICEA");
        assert!(back.tokens == Some(tokens("at1")));
        assert!(!back.soft_logout && !back.needs_reauth());
        // No mark is written while there is none.
        assert!(!kv.get(RECORD).unwrap().contains("soft_logout"));

        let target = back.target();
        assert_eq!(target.kind, ReauthKind::Browser);
        assert_eq!(target.client_id.as_deref(), Some("01CLIENT"));
        assert_eq!(target.device_id, "DEVICEA");
        let Some(AuthSession::OAuth(session)) = back.auth_session() else {
            panic!("an OAuth session");
        };
        assert_eq!(session.client_id.as_str(), "01CLIENT");
        assert_eq!(session.user.meta.device_id.as_str(), "DEVICEA");
        assert_eq!(session.user.tokens.access_token, "at1");
        assert_eq!(
            session.user.tokens.refresh_token.as_deref(),
            Some("at1-refresh")
        );
    }

    #[test]
    fn a_password_login_restores_as_one() {
        let kv = MemoryKv::default();
        let mut record = oauth_record();
        record.login = Login::Password;
        record.write(&kv).unwrap();
        let back = read_back(&kv);
        assert_eq!(back.target().kind, ReauthKind::Password);
        assert_eq!(back.target().client_id, None);
        let Some(AuthSession::Matrix(session)) = back.auth_session() else {
            panic!("a Matrix session");
        };
        assert_eq!(session.meta.user_id.as_str(), "@alice:example.org");
        assert_eq!(session.tokens.access_token, "at1");
    }

    #[test]
    fn a_record_of_another_format_or_a_damaged_one_is_not_used() {
        let written = serde_json::to_value(oauth_record()).unwrap();
        let with = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut value = written.clone();
            change(&mut value);
            parse(&value.to_string())
        };
        assert!(matches!(
            with(&|v| v["version"] = 2.into()),
            Saved::OtherVersion
        ));
        assert!(matches!(
            with(&|v| v["version"] = 0.into()),
            Saved::OtherVersion
        ));
        // A newer format may change anything else too.
        assert!(matches!(
            with(&|v| {
                v["version"] = 7.into();
                v["login"] = "something new".into();
            }),
            Saved::OtherVersion
        ));
        let damaged: [&dyn Fn(&mut serde_json::Value); 7] = [
            &|v| {
                v.as_object_mut().unwrap().remove("version");
            },
            &|v| v["version"] = "1".into(),
            &|v| v["store"] = "mrw-0011223344aa".into(),
            &|v| v["store"] = format!("{STORE}x").into(),
            &|v| v["user"] = "alice".into(),
            &|v| v["homeserver"] = "not an address".into(),
            // A login by the browser with tokens but no client id cannot be refreshed.
            &|v| {
                v["login"].as_object_mut().unwrap().remove("client_id");
            },
        ];
        for change in damaged {
            assert!(matches!(with(change), Saved::Damaged));
        }
        assert!(matches!(parse("not json"), Saved::Damaged));
        assert!(matches!(parse("[1]"), Saved::Damaged));
        assert!(matches!(parse(""), Saved::Damaged));
    }

    #[test]
    fn the_soft_logout_mark_comes_back_and_a_new_login_clears_it() {
        let kv = MemoryKv::default();
        let mut record = oauth_record();
        record.mark_soft_logout();
        record.write(&kv).unwrap();
        let mut back = read_back(&kv);
        assert!(back.soft_logout && back.needs_reauth());
        assert!(back.tokens.is_none() && back.auth_session().is_none());
        // Logging in again keeps the server, the account, the device and the client.
        let target = back.target();
        assert_eq!(target.homeserver, "https://matrix.example.org/");
        assert_eq!(target.user_id, "@alice:example.org");
        assert_eq!(target.device_id, "DEVICEA");
        assert_eq!(target.client_id.as_deref(), Some("01CLIENT"));

        // Tokens of another account or device are not this session's.
        assert!(!back.take_tokens("@bob:example.org", "DEVICEA", tokens("x")));
        assert!(!back.take_tokens("@alice:example.org", "DEVICEB", tokens("x")));
        assert!(back.needs_reauth());
        assert!(back.take_tokens("@alice:example.org", "DEVICEA", tokens("at2")));
        back.write(&kv).unwrap();
        let again = read_back(&kv);
        assert!(!again.soft_logout && !again.needs_reauth());
        assert!(again.tokens == Some(tokens("at2")));
    }

    #[test]
    fn a_client_id_that_did_not_come_back_is_dropped_from_the_record() {
        let mut record = oauth_record();
        assert!(!record.drop_client_id("ANOTHER"));
        assert!(!record.needs_reauth());
        assert!(record.drop_client_id("01CLIENT"));
        assert!(record.needs_reauth());
        assert_eq!(record.target().client_id, None);
        // Still a record to log in again with.
        let kv = MemoryKv::default();
        record.write(&kv).unwrap();
        assert!(read_back(&kv).needs_reauth());
        let mut password = oauth_record();
        password.login = Login::Password;
        assert!(!password.drop_client_id("01CLIENT"));
    }

    #[test]
    fn removing_the_session_takes_the_passphrase_too() {
        let kv = MemoryKv::default();
        oauth_record().write(&kv).unwrap();
        kv.set(PASSPHRASE, "secret").unwrap();
        kv.set("mr.config", "kept").unwrap();
        remove(&kv);
        assert!(matches!(read(&kv), Saved::None));
        assert_eq!(kv.get(PASSPHRASE), None);
        assert_eq!(kv.get("mr.config").as_deref(), Some("kept"));
    }

    #[test]
    fn new_names_and_passphrases_are_hex_of_the_random_bytes() {
        let store = new_store_prefix(&[0xab; STORE_RANDOM]);
        assert_eq!(store, format!("mr-{}", "ab".repeat(STORE_RANDOM)));
        assert!(is_store_prefix(&store));
        assert_eq!(
            new_passphrase(&[7; PASSPHRASE_RANDOM]),
            "07".repeat(PASSPHRASE_RANDOM)
        );
    }

    #[test]
    fn at_start_our_databases_not_in_use_are_deleted() {
        let names: Vec<String> = [
            STORE,
            &format!("{STORE}::matrix-sdk-state"),
            &format!("{STORE}::matrix-sdk-crypto"),
            &format!("{STORE}::matrix-sdk-crypto-meta"),
            &format!("{STORE}::media"),
            &format!("backup-{STORE}-1764300000000"),
            OTHER,
            &format!("{OTHER}::matrix-sdk-crypto"),
            &format!("{OTHER}::event-cache"),
            &format!("backup-{OTHER}-1764300000000"),
            // The test build's (step 19), another site's, and look-alikes.
            "mrw-0a1b2c3d4e5f",
            "mrw-0a1b2c3d4e5f::matrix-sdk-crypto",
            "keyval-store",
            "mr-00112233",
            &format!("{STORE}0"),
            &format!("{STORE}-x"),
            &format!("backup-{STORE}"),
            &format!("backup-{STORE}::x"),
            "MR-00112233445566778899AABB",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        let others = [
            OTHER.to_owned(),
            format!("{OTHER}::matrix-sdk-crypto"),
            format!("{OTHER}::event-cache"),
            format!("backup-{OTHER}-1764300000000"),
        ];
        assert_eq!(unused_databases(&names, Some(STORE)), others);
        // No session: every store of ours goes, nothing else.
        let mut all: Vec<String> = names[..6].to_vec();
        all.extend(others.iter().cloned());
        assert_eq!(unused_databases(&names, None), all);

        // Another version's record or a damaged one: no store is known to be unused.
        assert_eq!(Saved::OtherVersion.stores_in_use(), None);
        assert_eq!(Saved::Damaged.stores_in_use(), None);
        assert_eq!(Saved::None.stores_in_use(), Some(None));
        assert_eq!(
            Saved::Record(oauth_record()).stores_in_use(),
            Some(Some(STORE))
        );
    }
}
