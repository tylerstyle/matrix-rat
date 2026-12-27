//! One-time cleanup of the phase 1 test build's leftovers on the same origin
//! (docs/developers/WEB-PHASE-2.md §2, "The test build's leftovers on the same origin, at the first
//! start"):
//!
//! - `localStorage`: `mrw.session`, `mrw.passphrase`, and (from earlier test builds)
//!   `mrw.oauth`.
//! - `sessionStorage`: `mrw.oauth`.
//! - IndexedDB: every database whose name starts with `mrw-` (or `backup-mrw-` from a
//!   state-store migration). When `indexedDB.databases()` is unavailable, the six known
//!   database names for the `mrw-…` store prefix in `mrw.session` are deleted directly.
//!
//! Before deleting, any saved session in `mrw.session` is logged out on a best-effort
//! basis — only after its homeserver passes [`oauth::https_or_loopback`] (`https:`, or
//! `http:` on loopback only) with no embedded credentials, query or fragment, and without
//! following redirects. For OAuth sessions, the revocation endpoint from the homeserver's
//! auth metadata must pass [`oauth::require_https`]. Whatever the logout does (offline,
//! expired token, refused address, corrupt JSON), every `mrw.*` key and `mrw-*` database
//! is deleted, and no `mr.*` key or `mr-*` database is ever touched.
//!
//! Nothing here has a `Debug`: it handles tokens and homeserver addresses.

use serde::Deserialize;
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use super::kv::Kv;
use super::oauth;

/// The test build's saved session in `localStorage`.
pub(crate) const SESSION_KEY: &str = "mrw.session";
/// The test build's IndexedDB passphrase in `localStorage`.
pub(crate) const PASSPHRASE_KEY: &str = "mrw.passphrase";
/// The test build's pending OAuth login in `sessionStorage` (and `localStorage` in
/// earlier test builds).
pub(crate) const OAUTH_KEY: &str = "mrw.oauth";

/// IndexedDB prefix of the test build's stores (never `mr-`).
const STORE_PREFIX: &str = "mrw-";
/// Migration backup prefix of the test build's stores (never `backup-mr-`).
const MIGRATION_BACKUP_PREFIX: &str = "backup-mrw-";

/// Path of the Matrix password-session logout endpoint.
const LOGOUT_PATH: &str = "/_matrix/client/v3/logout";
/// Paths of the Matrix OAuth authorization-server metadata endpoint (Matrix 1.15, then
/// MSC2965 fallback for older servers).
const AUTH_METADATA_PATHS: [&str; 2] = [
    "/_matrix/client/v1/auth_metadata",
    "/_matrix/client/unstable/org.matrix.msc2965/auth_metadata",
];

/// Known IndexedDB suffixes created by `matrix-sdk-indexeddb` under a store
/// prefix, used only as a fallback when `indexedDB.databases()` is unavailable.
const FALLBACK_SUFFIXES: [&str; 5] = [
    "::matrix-sdk-state",
    "::matrix-sdk-crypto",
    "::matrix-sdk-crypto-meta",
    "::event_cache",
    "::media",
];

/// How to log out the test build's device before deleting its leftovers.
pub(crate) enum LogoutPlan {
    /// A password login: `POST /_matrix/client/v3/logout` on the validated homeserver.
    Password {
        logout_url: Url,
        access_token: Zeroizing<String>,
    },
    /// An OAuth login: discover `revocation_endpoint` from the homeserver's auth metadata
    /// (verified with `require_https`), then revoke `refresh_token` and `access_token`
    /// (RFC 7009).
    OAuth {
        metadata_urls: [Url; 2],
        client_id: String,
        access_token: Option<Zeroizing<String>>,
        refresh_token: Option<Zeroizing<String>>,
    },
}

/// What the parsed `mrw.session` says about logging out the test build's device.
pub(crate) enum LogoutDecision {
    /// No usable session or tokens to log out (absent, corrupt, or missing tokens).
    None,
    /// A session had tokens, but its homeserver failed validation (`require_https`,
    /// loopback-only `http`, no embedded credentials/query/fragment): skip logout.
    RefusedHomeserver,
    /// Ready to attempt best-effort logout.
    Plan(Box<LogoutPlan>),
}

/// What was found of the test build on this origin.
pub(crate) struct Leftovers {
    pub(crate) logout: LogoutDecision,
    /// IndexedDB database names to delete (every entry starts with `mrw-` or
    /// `backup-mrw-`).
    pub(crate) databases: Vec<String>,
}

/// Inspects storage and IndexedDB names for phase 1 test-build leftovers.
///
/// Returns `None` when nothing from the test build exists, so normal starts do zero
/// network or deletion work.
pub(crate) fn inspect(
    local: &dyn Kv,
    session: Option<&dyn Kv>,
    databases: Option<&[String]>,
) -> Option<Leftovers> {
    let raw_session = local.get(SESSION_KEY).map(Zeroizing::new);
    let has_session = raw_session.is_some();
    let has_passphrase = local.get(PASSPHRASE_KEY).is_some();
    let has_local_oauth = local.get(OAUTH_KEY).is_some();
    let has_session_oauth = session.and_then(|s| s.get(OAUTH_KEY)).is_some();

    let (logout, fallback_store) = match raw_session.as_deref() {
        Some(raw) => parse_session(raw),
        None => (LogoutDecision::None, None),
    };
    drop(raw_session);

    let dbs = databases_to_delete(databases, fallback_store.as_deref());
    let has_any =
        has_session || has_passphrase || has_local_oauth || has_session_oauth || !dbs.is_empty();

    has_any.then_some(Leftovers {
        logout,
        databases: dbs,
    })
}

/// Removes all test-build keys from `localStorage` and `sessionStorage`, never touching
/// any `mr.*` key.
pub(crate) fn remove_keys(local: &dyn Kv, session: Option<&dyn Kv>) {
    local.remove(SESSION_KEY);
    local.remove(PASSPHRASE_KEY);
    local.remove(OAUTH_KEY);
    if let Some(session) = session {
        session.remove(OAUTH_KEY);
    }
}

/// Removes only the test-build key from `sessionStorage` (used when `localStorage` is
/// unavailable).
pub(crate) fn remove_session_keys(session: &dyn Kv) {
    session.remove(OAUTH_KEY);
}

/// Validates a saved test-build homeserver address: `https:` (or `http:` ONLY on
/// loopback: `localhost`, `127.0.0.1`, `[::1]`), with a host and no embedded credentials,
/// query string, or fragment.
pub(crate) fn validate_homeserver(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !oauth::https_or_loopback(&url) {
        return None;
    }
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

/// Builds a same-origin Matrix endpoint URL on the validated `homeserver`.
fn homeserver_endpoint(homeserver: &Url, path: &str) -> Option<Url> {
    let base = homeserver.as_str().trim_end_matches('/');
    let endpoint = Url::parse(&format!("{base}{path}")).ok()?;
    (endpoint.origin() == homeserver.origin()).then_some(endpoint)
}

/// Parses `revocation_endpoint` from an OAuth authorization server metadata JSON body
/// and enforces strict `https:` (never `http:`, never embedded credentials, never
/// fragment).
pub(crate) fn parse_revocation_endpoint(body: &str) -> Option<Url> {
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(default)]
        revocation_endpoint: Option<String>,
    }
    let meta: Metadata = serde_json::from_str(body).ok()?;
    let raw = meta.revocation_endpoint?;
    let url = Url::parse(&raw).ok()?;
    if !oauth::require_https(&url)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

/// Whether `name` is an IndexedDB database created by the phase 1 test build (`mrw-…` or
/// a migration copy `backup-mrw-…`). Never matches `mr-…` or `backup-mr-…`.
pub(crate) fn is_test_build_database(name: &str) -> bool {
    name.strip_prefix(STORE_PREFIX)
        .is_some_and(|rest| !rest.is_empty())
        || name
            .strip_prefix(MIGRATION_BACKUP_PREFIX)
            .is_some_and(|rest| !rest.is_empty())
}

/// Whether `store` from `mrw.session` is a valid test-build store prefix for the
/// no-`indexedDB.databases()` fallback (`mrw-` followed by a non-empty suffix, without
/// `::`). Never accepts `mr-…`.
fn is_test_store_prefix(store: &str) -> bool {
    store
        .strip_prefix(STORE_PREFIX)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains("::"))
}

/// Selects the IndexedDB database names to delete:
/// - When `indexedDB.databases()` succeeded (`Some(names)`), every `mrw-…` /
///   `backup-mrw-…` database in `names`.
/// - When `indexedDB.databases()` is unavailable (`None`), the six known SDK databases
///   for `fallback_store` (if it is a valid `mrw-…` prefix).
pub(crate) fn databases_to_delete(
    names: Option<&[String]>,
    fallback_store: Option<&str>,
) -> Vec<String> {
    match names {
        Some(names) => names
            .iter()
            .filter(|name| is_test_build_database(name))
            .cloned()
            .collect(),
        None => match fallback_store.filter(|store| is_test_store_prefix(store)) {
            Some(store) => {
                let mut targets = Vec::with_capacity(1 + FALLBACK_SUFFIXES.len());
                targets.push(store.to_owned());
                for suffix in FALLBACK_SUFFIXES {
                    targets.push(format!("{store}{suffix}"));
                }
                targets
            }
            None => Vec::new(),
        },
    }
}

#[derive(Deserialize)]
struct RawSaved {
    #[serde(default)]
    homeserver: String,
    #[serde(default)]
    store: String,
    #[serde(default)]
    auth: Option<RawAuth>,
}

#[derive(Deserialize)]
struct RawStoreOnly {
    #[serde(default)]
    store: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum RawAuth {
    Password {
        session: RawSession,
    },
    OAuth {
        #[serde(default)]
        client_id: String,
        session: RawSession,
    },
}

#[derive(Deserialize)]
struct RawSession {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

impl Drop for RawSession {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(refresh) = &mut self.refresh_token {
            refresh.zeroize();
        }
    }
}

/// Parses `mrw.session` into a logout decision and an optional validated `mrw-…` store
/// prefix for the no-`databases()` fallback. Malformed or partial JSON never panics.
pub(crate) fn parse_session(raw: &str) -> (LogoutDecision, Option<String>) {
    let saved: RawSaved = match serde_json::from_str(raw) {
        Ok(saved) => saved,
        Err(_) => {
            // Even when `auth` is malformed, recover a valid `mrw-…` store prefix if
            // present so browsers without `indexedDB.databases()` still delete it.
            let store = serde_json::from_str::<RawStoreOnly>(raw)
                .ok()
                .map(|only| only.store)
                .filter(|store| is_test_store_prefix(store));
            return (LogoutDecision::None, store);
        }
    };

    let fallback_store = is_test_store_prefix(&saved.store).then(|| saved.store.clone());

    let Some(auth) = saved.auth else {
        return (LogoutDecision::None, fallback_store);
    };

    match auth {
        RawAuth::Password { session } => {
            if session.access_token.is_empty() {
                return (LogoutDecision::None, fallback_store);
            }
            let Some(homeserver) = validate_homeserver(&saved.homeserver) else {
                return (LogoutDecision::RefusedHomeserver, fallback_store);
            };
            let Some(logout_url) = homeserver_endpoint(&homeserver, LOGOUT_PATH) else {
                return (LogoutDecision::RefusedHomeserver, fallback_store);
            };
            (
                LogoutDecision::Plan(Box::new(LogoutPlan::Password {
                    logout_url,
                    access_token: Zeroizing::new(session.access_token.clone()),
                })),
                fallback_store,
            )
        }
        RawAuth::OAuth { client_id, session } => {
            let access_token = (!session.access_token.is_empty())
                .then(|| Zeroizing::new(session.access_token.clone()));
            let refresh_token = session
                .refresh_token
                .as_ref()
                .filter(|token| !token.is_empty())
                .map(|token| Zeroizing::new(token.clone()));
            if client_id.trim().is_empty() || (access_token.is_none() && refresh_token.is_none()) {
                return (LogoutDecision::None, fallback_store);
            }
            let Some(homeserver) = validate_homeserver(&saved.homeserver) else {
                return (LogoutDecision::RefusedHomeserver, fallback_store);
            };
            let (Some(v1), Some(unstable)) = (
                homeserver_endpoint(&homeserver, AUTH_METADATA_PATHS[0]),
                homeserver_endpoint(&homeserver, AUTH_METADATA_PATHS[1]),
            ) else {
                return (LogoutDecision::RefusedHomeserver, fallback_store);
            };
            (
                LogoutDecision::Plan(Box::new(LogoutPlan::OAuth {
                    metadata_urls: [v1, unstable],
                    client_id,
                    access_token,
                    refresh_token,
                })),
                fallback_store,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::kv::MemoryKv;
    use super::*;

    fn password_json(homeserver: &str, store: &str, access_token: &str) -> String {
        serde_json::json!({
            "homeserver": homeserver,
            "store": store,
            "auth": {
                "kind": "password",
                "session": {
                    "user_id": "@alice:example.org",
                    "device_id": "OLDDEV",
                    "access_token": access_token,
                    "refresh_token": "old-refresh"
                }
            }
        })
        .to_string()
    }

    fn oauth_json(
        homeserver: &str,
        store: &str,
        client_id: &str,
        access_token: &str,
        refresh_token: Option<&str>,
    ) -> String {
        serde_json::json!({
            "homeserver": homeserver,
            "store": store,
            "auth": {
                "kind": "oauth",
                "client_id": client_id,
                "session": {
                    "user_id": "@alice:matrix.org",
                    "device_id": "OAUTHDEV",
                    "access_token": access_token,
                    "refresh_token": refresh_token
                }
            }
        })
        .to_string()
    }

    #[test]
    fn parses_password_and_oauth_sessions_as_web_spike_wrote_them() {
        let pw = password_json("https://matrix.example.org/", "mrw-0a1b2c3d4e5f", "tok-pw");
        let (decision, store) = parse_session(&pw);
        assert_eq!(store.as_deref(), Some("mrw-0a1b2c3d4e5f"));
        match decision {
            LogoutDecision::Plan(plan) => match *plan {
                LogoutPlan::Password {
                    logout_url,
                    access_token,
                } => {
                    assert_eq!(
                        logout_url.as_str(),
                        "https://matrix.example.org/_matrix/client/v3/logout"
                    );
                    assert_eq!(access_token.as_str(), "tok-pw");
                }
                LogoutPlan::OAuth { .. } => panic!("expected password logout plan"),
            },
            LogoutDecision::None | LogoutDecision::RefusedHomeserver => {
                panic!("expected password logout plan");
            }
        }

        // Subpath on homeserver is preserved while staying on the same origin.
        let sub = password_json(
            "https://matrix.example.org/matrix/",
            "mrw-0a1b2c3d4e5f",
            "tok-sub",
        );
        let (decision, _) = parse_session(&sub);
        match decision {
            LogoutDecision::Plan(plan) => match *plan {
                LogoutPlan::Password { logout_url, .. } => {
                    assert_eq!(
                        logout_url.as_str(),
                        "https://matrix.example.org/matrix/_matrix/client/v3/logout"
                    );
                }
                LogoutPlan::OAuth { .. } => panic!("expected password logout plan"),
            },
            _ => panic!("expected password logout plan"),
        }

        // OAuth session with both access and refresh tokens.
        let oa = oauth_json(
            "https://matrix-client.matrix.org/",
            "mrw-112233445566",
            "01CLIENTID",
            "mat_access",
            Some("mar_refresh"),
        );
        let (decision, store) = parse_session(&oa);
        assert_eq!(store.as_deref(), Some("mrw-112233445566"));
        match decision {
            LogoutDecision::Plan(plan) => match *plan {
                LogoutPlan::OAuth {
                    metadata_urls,
                    client_id,
                    access_token,
                    refresh_token,
                } => {
                    assert_eq!(
                        metadata_urls[0].as_str(),
                        "https://matrix-client.matrix.org/_matrix/client/v1/auth_metadata"
                    );
                    assert_eq!(
                        metadata_urls[1].as_str(),
                        "https://matrix-client.matrix.org/_matrix/client/unstable/org.matrix.msc2965/auth_metadata"
                    );
                    assert_eq!(client_id, "01CLIENTID");
                    assert_eq!(
                        access_token.as_deref().map(String::as_str),
                        Some("mat_access")
                    );
                    assert_eq!(
                        refresh_token.as_deref().map(String::as_str),
                        Some("mar_refresh")
                    );
                }
                LogoutPlan::Password { .. } => panic!("expected oauth logout plan"),
            },
            _ => panic!("expected oauth logout plan"),
        }

        // OAuth session without refresh token still revokes the access token.
        let oa_no_refresh = oauth_json(
            "https://matrix-client.matrix.org",
            "mrw-abcdef012345",
            "01CLIENTID",
            "mat_only",
            None,
        );
        let (decision, _) = parse_session(&oa_no_refresh);
        match decision {
            LogoutDecision::Plan(plan) => match *plan {
                LogoutPlan::OAuth {
                    access_token,
                    refresh_token,
                    ..
                } => {
                    assert_eq!(
                        access_token.as_deref().map(String::as_str),
                        Some("mat_only")
                    );
                    assert!(refresh_token.is_none());
                }
                LogoutPlan::Password { .. } => panic!("expected oauth logout plan"),
            },
            _ => panic!("expected oauth logout plan"),
        }
    }

    #[test]
    fn corrupt_or_incomplete_session_never_panics_and_still_recovers_store() {
        for raw in [
            "",
            "not json at all",
            "[]",
            "{}",
            r#"{"homeserver":"https://matrix.example.org"}"#,
            r#"{"homeserver":"https://matrix.example.org","store":"mrw-abc","auth":{"kind":"password","session":{"access_token":""}}}"#,
            r#"{"homeserver":"https://matrix.example.org","store":"mrw-abc","auth":{"kind":"oauth","client_id":"","session":{"access_token":"tok"}}}"#,
            r#"{"homeserver":"https://matrix.example.org","store":"mrw-abc","auth":{"kind":"oauth","client_id":"cid","session":{"access_token":""}}}"#,
            r#"{"homeserver":"https://matrix.example.org","store":"mrw-abc","auth":{"kind":"unknown"}}"#,
        ] {
            let (decision, _) = parse_session(raw);
            assert!(matches!(decision, LogoutDecision::None), "input: {raw}");
        }

        // Malformed auth still recovers a valid `mrw-` store for fallback deletion.
        let (_, store) = parse_session(r#"{"store":"mrw-deadbeef","auth":{"kind":"broken"}}"#);
        assert_eq!(store.as_deref(), Some("mrw-deadbeef"));

        // A crafted `mr-` store in `mrw.session` is NEVER accepted for fallback deletion.
        let (_, store) =
            parse_session(r#"{"store":"mr-00112233445566778899aabb","auth":{"kind":"broken"}}"#);
        assert_eq!(store, None);
    }

    #[test]
    fn require_https_allows_https_and_loopback_http_only() {
        for allowed in [
            "https://matrix.example.org",
            "https://matrix.example.org/",
            "https://matrix.example.org:8448/",
            "https://matrix.example.org/subpath/",
            "http://127.0.0.1:6167",
            "http://127.0.0.1:8101/",
            "http://localhost:8008",
            "http://localhost/",
            "http://[::1]:8008/",
            "HTTPS://MATRIX.EXAMPLE.ORG/",
            "HTTP://LOCALHOST:8008/",
        ] {
            assert!(
                validate_homeserver(allowed).is_some(),
                "expected allowed: {allowed}"
            );
            let raw = password_json(allowed, "mrw-010203040506", "tok");
            let (decision, _) = parse_session(&raw);
            assert!(
                matches!(
                    decision,
                    LogoutDecision::Plan(ref plan) if matches!(**plan, LogoutPlan::Password { .. })
                ),
                "expected plan for {allowed}"
            );
        }

        for refused in [
            "http://evil.example.org",
            "http://evil.example.org/",
            "http://evil.example.org:8008/",
            "http://192.168.1.20:8008/",
            "http://127.0.0.2:8008/",
            "http://localhost.evil.org/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/plain,hello",
            "ftp://matrix.example.org/",
            "https://user:pass@matrix.example.org/",
            "https://user@matrix.example.org/",
            "https://:pass@matrix.example.org/",
            "http://user:pass@127.0.0.1:6167/",
            "https://matrix.example.org/?foo=bar",
            "https://matrix.example.org/#frag",
            "//matrix.example.org/",
            "not a url",
            "",
        ] {
            assert!(
                validate_homeserver(refused).is_none(),
                "expected refused: {refused}"
            );
            let raw = password_json(refused, "mrw-010203040506", "tok");
            let (decision, store) = parse_session(&raw);
            assert!(
                matches!(decision, LogoutDecision::RefusedHomeserver),
                "expected RefusedHomeserver for {refused}"
            );
            // Store is still recovered so deletion still happens!
            assert_eq!(store.as_deref(), Some("mrw-010203040506"));
        }
    }

    #[test]
    fn revocation_endpoint_requires_strict_https() {
        assert_eq!(
            parse_revocation_endpoint(
                r#"{"revocation_endpoint":"https://account.matrix.org/oauth2/revoke"}"#
            )
            .as_ref()
            .map(Url::as_str),
            Some("https://account.matrix.org/oauth2/revoke")
        );
        for refused in [
            r#"{"revocation_endpoint":"http://account.matrix.org/oauth2/revoke"}"#,
            r#"{"revocation_endpoint":"http://127.0.0.1:8080/oauth2/revoke"}"#,
            r#"{"revocation_endpoint":"http://localhost:8080/oauth2/revoke"}"#,
            r#"{"revocation_endpoint":"https://user:pass@account.matrix.org/oauth2/revoke"}"#,
            r#"{"revocation_endpoint":"https://account.matrix.org/oauth2/revoke#frag"}"#,
            r#"{"revocation_endpoint":"javascript:alert(1)"}"#,
            r#"{"revocation_endpoint":""}"#,
            r#"{}"#,
            "not json",
        ] {
            assert!(
                parse_revocation_endpoint(refused).is_none(),
                "expected refused: {refused}"
            );
        }
    }

    #[test]
    fn database_prefix_filtering_selects_only_mrw_and_never_mr() {
        let all: Vec<String> = [
            "mrw-abc",
            "mrw-abc::matrix-sdk-crypto",
            "mrw-abc::matrix-sdk-crypto-meta",
            "mrw-abc::matrix-sdk-state",
            "mrw-abc::event_cache",
            "mrw-abc::media",
            "backup-mrw-abc-1764300000000",
            // Must NEVER be selected:
            "mr-abc",
            "mr-abc::matrix-sdk-crypto",
            "mr-00112233445566778899aabb",
            "mr-00112233445566778899aabb::matrix-sdk-crypto",
            "backup-mr-00112233445566778899aabb-1764300000000",
            "mrw-",
            "backup-mrw-",
            "mrw",
            "MRW-abc",
            "other",
            "keyval-store",
            "",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let selected = databases_to_delete(Some(&all), Some("mrw-fallback"));
        assert_eq!(
            selected,
            [
                "mrw-abc",
                "mrw-abc::matrix-sdk-crypto",
                "mrw-abc::matrix-sdk-crypto-meta",
                "mrw-abc::matrix-sdk-state",
                "mrw-abc::event_cache",
                "mrw-abc::media",
                "backup-mrw-abc-1764300000000",
            ]
        );
        assert!(selected.iter().all(|name| !name.starts_with("mr-")));
        assert!(selected.iter().all(|name| !name.starts_with("backup-mr-")));

        // Fallback when `indexedDB.databases()` is unavailable (`None`).
        let fallback = databases_to_delete(None, Some("mrw-0a1b2c3d4e5f"));
        assert_eq!(
            fallback,
            [
                "mrw-0a1b2c3d4e5f",
                "mrw-0a1b2c3d4e5f::matrix-sdk-state",
                "mrw-0a1b2c3d4e5f::matrix-sdk-crypto",
                "mrw-0a1b2c3d4e5f::matrix-sdk-crypto-meta",
                "mrw-0a1b2c3d4e5f::event_cache",
                "mrw-0a1b2c3d4e5f::media",
            ]
        );
        // Refuses non-`mrw-` or malformed fallback store names.
        for bad in [
            None,
            Some(""),
            Some("mrw-"),
            Some("mrw-a::b"),
            Some("mr-00112233445566778899aabb"),
            Some("other"),
        ] {
            assert!(
                databases_to_delete(None, bad).is_empty(),
                "expected empty fallback for {bad:?}"
            );
        }
    }

    #[test]
    fn inspect_returns_none_when_clean_and_remove_never_touches_mr_keys() {
        let local = MemoryKv::default();
        let session = MemoryKv::default();
        local.set("mr.session", r#"{"version":1}"#).unwrap();
        local.set("mr.passphrase", "keep-passphrase").unwrap();
        local.set("mr.config", "theme = \"default\"\n").unwrap();
        local.set("mr.oauth.clients", "{}").unwrap();
        session.set("mr.oauth.pending", "{}").unwrap();
        session.set("mr.note", "logged-out-untold").unwrap();

        let only_mr_dbs = vec![
            "mr-00112233445566778899aabb".to_owned(),
            "mr-00112233445566778899aabb::matrix-sdk-crypto".to_owned(),
        ];
        assert!(inspect(&local, Some(&session), Some(&only_mr_dbs)).is_none());
        assert!(inspect(&local, Some(&session), None).is_none());

        // Seed leftovers alongside `mr.*` keys: inspect finds them, and remove deletes
        // only `mrw.*`.
        local
            .set(
                SESSION_KEY,
                &password_json("http://evil.example.org/", "mrw-old", "tok"),
            )
            .unwrap();
        local.set(PASSPHRASE_KEY, "old-pass").unwrap();
        local.set(OAUTH_KEY, "old-local-oauth").unwrap();
        session.set(OAUTH_KEY, "old-session-oauth").unwrap();

        let mut dbs = only_mr_dbs.clone();
        dbs.push("mrw-old".to_owned());
        dbs.push("mrw-old::matrix-sdk-crypto".to_owned());

        let found = inspect(&local, Some(&session), Some(&dbs)).expect("leftovers found");
        assert!(matches!(found.logout, LogoutDecision::RefusedHomeserver));
        assert_eq!(found.databases, ["mrw-old", "mrw-old::matrix-sdk-crypto"]);

        remove_keys(&local, Some(&session));
        assert_eq!(local.get(SESSION_KEY), None);
        assert_eq!(local.get(PASSPHRASE_KEY), None);
        assert_eq!(local.get(OAUTH_KEY), None);
        assert_eq!(session.get(OAUTH_KEY), None);

        // Every `mr.*` key stays untouched.
        assert_eq!(local.get("mr.session").as_deref(), Some(r#"{"version":1}"#));
        assert_eq!(
            local.get("mr.passphrase").as_deref(),
            Some("keep-passphrase")
        );
        assert_eq!(
            local.get("mr.config").as_deref(),
            Some("theme = \"default\"\n")
        );
        assert_eq!(local.get("mr.oauth.clients").as_deref(), Some("{}"));
        assert_eq!(session.get("mr.oauth.pending").as_deref(), Some("{}"));
        assert_eq!(session.get("mr.note").as_deref(), Some("logged-out-untold"));

        // Removing session-only leftovers leaves `mr.oauth.pending` untouched too.
        session.set(OAUTH_KEY, "stale").unwrap();
        remove_session_keys(&session);
        assert_eq!(session.get(OAUTH_KEY), None);
        assert_eq!(session.get("mr.oauth.pending").as_deref(), Some("{}"));
    }
}
