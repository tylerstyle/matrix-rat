//! Logging in by the browser with OAuth 2.0, by redirect (docs/WEB-PHASE-2.md §2): the
//! page goes to the account service, which sends the browser back to the page's own
//! address with `?code=…&state=…` (or `?error=…`).
//!
//! matrix-sdk keeps the PKCE verifier and the state of a started login only in memory,
//! and the redirect loads the page anew; so the SDK discovers the server and registers
//! the client, and this module keeps the login under way in `sessionStorage` (this tab
//! only), reads the answer, and makes the token request's body; `browser` sends it and
//! hands the tokens to `Client::restore_session`, as the SDK's own login would. What is
//! here is pure, tested natively.
//!
//! The verifier, the state, the code and the tokens are secrets: nothing here has a
//! `Debug`, and none of them goes into a log, a note or an error.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use matrix_sdk::ruma::OwnedUserId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::kv::{Kv, Refused};

/// The login under way, in `sessionStorage`.
pub(crate) const PENDING: &str = "mr.oauth.pending";
/// The registered client ids, in `localStorage`, by account service and redirect address.
pub(crate) const CLIENTS: &str = "mr.oauth.clients";
/// The stable scope names (the SDK's since 0.20): the whole client-server API, and the
/// device the token is for.
const SCOPE_API: &str = "urn:matrix:client:api:*";
const SCOPE_DEVICE: &str = "urn:matrix:client:device:";
/// Random bytes in a PKCE verifier (43 characters, RFC 7636 §4.1) and in a state.
pub(crate) const VERIFIER_RANDOM: usize = 32;
pub(crate) const STATE_RANDOM: usize = 16;
/// A refusal's error code is shown on the login screen: so long at most.
const MAX_CODE: usize = 40;

/// Said by the login screen.
pub(crate) const ORPHAN: &str = "No OAuth login was started here; try again here.";
pub(crate) const OTHER_LOGIN: &str =
    "The answer that came back is not for the login started here; try again here.";
pub(crate) const INVALID_CLIENT: &str = "The account service no longer knows this app's \
     registration: log in with the browser again to register it anew.";
/// Said while the login starts again by itself after `invalid_client`.
pub(crate) const REGISTERING_AGAIN: &str =
    "The account service no longer knew this app: registering it again.";

/// How this page registers with an account service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Registration {
    /// On https: a web client, the app's address its `client_uri`.
    Web,
    /// On http://localhost, 127.0.0.1 or [::1] (`trunk serve`): a native client with a
    /// loopback redirect, since account services refuse a web client with one.
    Native,
}

/// How a page at `protocol` (`location.protocol`, with its colon) and `hostname`
/// (`location.hostname`) registers; None on plain http elsewhere (a phone on the LAN),
/// where a login by the browser is not offered.
pub(crate) fn registration_kind(protocol: &str, hostname: &str) -> Option<Registration> {
    match protocol {
        "https:" => Some(Registration::Web),
        "http:" if is_loopback(hostname) => Some(Registration::Native),
        _ => None,
    }
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// The account service's endpoints must be https: the code and the tokens go there.
pub(crate) fn require_https(url: &Url) -> bool {
    url.scheme() == "https"
}

/// The homeserver gets the access token: https, or http only on this machine.
pub(crate) fn https_or_loopback(url: &Url) -> bool {
    require_https(url) || (url.scheme() == "http" && url.host_str().is_some_and(is_loopback))
}

/// A PKCE verifier from random bytes (base64url, RFC 7636 §4.1).
pub(crate) fn verifier(random: &[u8; VERIFIER_RANDOM]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// The S256 challenge of `verifier` (RFC 7636 §4.2).
pub(crate) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A state from random bytes.
pub(crate) fn state(random: &[u8; STATE_RANDOM]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// The scope of a login: the API, for `device_id`.
fn scope(device_id: &str) -> String {
    format!("{SCOPE_API} {SCOPE_DEVICE}{device_id}")
}

/// A login under way, kept over the redirect in this tab's `sessionStorage`.
#[derive(Serialize, Deserialize)]
pub(crate) struct Pending {
    pub homeserver: String,
    pub issuer: String,
    pub client_id: String,
    pub token_endpoint: String,
    pub redirect_uri: String,
    pub state: String,
    pub verifier: String,
    pub device_id: String,
    /// A login again of the saved session's device and stores (`reauth_browser`).
    #[serde(default)]
    pub reauth: bool,
    /// The login started again by itself after the token endpoint's `invalid_client`:
    /// it does not start again a second time.
    #[serde(default)]
    pub again: bool,
}

impl Pending {
    pub(crate) fn write(&self, kv: &dyn Kv) -> Result<(), Refused> {
        let text = Zeroizing::new(serde_json::to_string(self).map_err(|_| Refused)?);
        kv.set(PENDING, &text)
    }
}

/// Where the browser is sent: the authorization endpoint with the login's parameters,
/// and for a login again the account (`login_hint`, as the SDK's `user_id_hint`).
pub(crate) fn authorization_url(endpoint: &Url, pending: &Pending, user: Option<&str>) -> Url {
    let mut url = endpoint.clone();
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("response_mode", "query")
            .append_pair("client_id", &pending.client_id)
            .append_pair("redirect_uri", &pending.redirect_uri)
            .append_pair("scope", &scope(&pending.device_id))
            .append_pair("state", &pending.state)
            .append_pair("code_challenge", &challenge(&pending.verifier))
            .append_pair("code_challenge_method", "S256");
        if let Some(user) = user {
            query.append_pair("login_hint", &format!("mxid:{user}"));
        }
    }
    url
}

/// The parameters of `search` (`location.search`, with or without its `?`).
fn parameters(search: &str) -> Vec<(String, String)> {
    let query = search.strip_prefix('?').unwrap_or(search);
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn values<'a>(parameters: &'a [(String, String)], name: &'a str) -> impl Iterator<Item = &'a str> {
    parameters
        .iter()
        .filter(move |(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Whether the page's address holds an account service's answer: a state, and a code
/// or an error.
pub(crate) fn is_answer(search: &str) -> bool {
    let parameters = parameters(search);
    let has = |name| values(&parameters, name).next().is_some();
    has("state") && (has("code") || has("error"))
}

/// The answer to the login under way.
pub(crate) enum Answer {
    /// The code, for the token request.
    Code(Zeroizing<String>),
    /// The account service said no (`access_denied`: refused or cancelled), with its
    /// error code, cut to letters, digits and `_`.
    Refused(String),
}

/// An answer that cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// Its state is not the login's: an answer to another login, or one made up.
    OtherLogin,
    /// Neither a code nor an error.
    NoCode,
}

/// Reads the answer in `search` to the login whose state is `state`. The state is
/// checked first, for an error too.
pub(crate) fn read_answer(search: &str, state: &str) -> Result<Answer, Unusable> {
    let parameters = parameters(search);
    let states: Vec<&str> = values(&parameters, "state").collect();
    if states != [state] {
        return Err(Unusable::OtherLogin);
    }
    if let Some(error) = values(&parameters, "error").next() {
        return Ok(Answer::Refused(error_code(error)));
    }
    let codes: Vec<&str> = values(&parameters, "code").collect();
    match codes.as_slice() {
        [code] if !code.is_empty() => Ok(Answer::Code(Zeroizing::new((*code).to_owned()))),
        _ => Err(Unusable::NoCode),
    }
}

/// An OAuth error code as it may be shown: letters, digits and `_`, at most
/// [`MAX_CODE`] of them.
fn error_code(raw: &str) -> String {
    let code: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(MAX_CODE)
        .collect();
    if code.is_empty() {
        "unknown".to_owned()
    } else {
        code
    }
}

/// What the login screen says of a refusal.
pub(crate) fn refused_note(code: &str) -> String {
    format!("The login was not completed ({code}); try again here.")
}

/// The token request's body (`application/x-www-form-urlencoded`).
pub(crate) fn token_request(pending: &Pending, code: &str) -> Zeroizing<String> {
    Zeroizing::new(
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("redirect_uri", &pending.redirect_uri)
            .append_pair("client_id", &pending.client_id)
            .append_pair("code_verifier", &pending.verifier)
            .finish(),
    )
}

/// The tokens the token endpoint granted.
pub(crate) struct Granted {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

/// Reads a successful token answer: a bearer access token, and a refresh token if
/// there is one.
pub(crate) fn read_granted(body: &str) -> Option<Granted> {
    #[derive(Deserialize)]
    struct Answer {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        token_type: Option<String>,
    }
    let answer: Answer = serde_json::from_str(body).ok()?;
    let bearer = answer
        .token_type
        .as_deref()
        .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
    (bearer && !answer.access_token.is_empty()).then_some(Granted {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token.filter(|token| !token.is_empty()),
    })
}

/// Why the answer to `/account/whoami` cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotWhoAmI {
    /// Not an answer with an account in it.
    Unreadable,
    /// It names another device than the one the login asked for (in its scope).
    OtherDevice,
}

/// The account the access token is for, from `/account/whoami`'s answer, if it names
/// the device the login asked for (or none: the scope asked for it).
pub(crate) fn read_whoami(body: &str, device_id: &str) -> Result<OwnedUserId, NotWhoAmI> {
    #[derive(Deserialize)]
    struct WhoAmI {
        user_id: String,
        #[serde(default)]
        device_id: Option<String>,
    }
    let answer: WhoAmI = serde_json::from_str(body).map_err(|_| NotWhoAmI::Unreadable)?;
    let user = OwnedUserId::try_from(answer.user_id).map_err(|_| NotWhoAmI::Unreadable)?;
    match answer.device_id {
        Some(device) if device != device_id => Err(NotWhoAmI::OtherDevice),
        Some(_) | None => Ok(user),
    }
}

/// Why the token endpoint refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It no longer knows the client id: the entry goes from the cache, and the login
    /// starts again with a new registration, once ([`after_invalid_client`]).
    InvalidClient,
    /// Any other error code, as it may be shown.
    Other(String),
}

/// Reads a token endpoint's error answer (RFC 6749 §5.2).
pub(crate) fn read_refusal(body: &str) -> Refusal {
    #[derive(Deserialize)]
    struct Error {
        error: String,
    }
    match serde_json::from_str::<Error>(body) {
        Ok(Error { error }) if error == "invalid_client" => Refusal::InvalidClient,
        Ok(Error { error }) => Refusal::Other(error_code(&error)),
        Err(_) => Refusal::Other(error_code("")),
    }
}

/// What follows the token endpoint's `invalid_client` for the login `pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterInvalidClient {
    /// The login starts again at once, registering anew.
    StartAgain,
    /// It was started again already: the login screen says so, and the user decides.
    GiveUp,
}

pub(crate) fn after_invalid_client(pending: &Pending) -> AfterInvalidClient {
    if pending.again {
        AfterInvalidClient::GiveUp
    } else {
        AfterInvalidClient::StartAgain
    }
}

/// The client cache's key: the account service and the redirect address, so that the
/// released app, a local `trunk serve` and a preview at another path never share a
/// client id. (A space cannot be in either address.)
pub(crate) fn client_key(issuer: &str, redirect_uri: &str) -> String {
    format!("{issuer} {redirect_uri}")
}

/// The cache; one that cannot be read is empty.
fn clients(kv: &dyn Kv) -> BTreeMap<String, String> {
    kv.get(CLIENTS)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_clients(kv: &dyn Kv, clients: &BTreeMap<String, String>) -> Result<(), Refused> {
    if clients.is_empty() {
        kv.remove(CLIENTS);
        return Ok(());
    }
    let text = serde_json::to_string(clients).map_err(|_| Refused)?;
    kv.set(CLIENTS, &text)
}

/// The client id registered for `issuer` and `redirect_uri`, if there is one.
pub(crate) fn cached_client(kv: &dyn Kv, issuer: &str, redirect_uri: &str) -> Option<String> {
    clients(kv).remove(&client_key(issuer, redirect_uri))
}

/// Keeps a newly registered client id.
pub(crate) fn remember_client(
    kv: &dyn Kv,
    issuer: &str,
    redirect_uri: &str,
    client_id: &str,
) -> Result<(), Refused> {
    let mut clients = clients(kv);
    clients.insert(client_key(issuer, redirect_uri), client_id.to_owned());
    write_clients(kv, &clients)
}

/// Drops `client_id` from the cache, if it is still the one kept for `issuer` and
/// `redirect_uri` (a newer registration stays).
pub(crate) fn forget_client(kv: &dyn Kv, issuer: &str, redirect_uri: &str, client_id: &str) {
    let mut clients = clients(kv);
    let key = client_key(issuer, redirect_uri);
    if clients.get(&key).map(String::as_str) == Some(client_id) {
        clients.remove(&key);
        let _ = write_clients(kv, &clients);
    }
}

/// What a page start finds of a login by the browser.
pub(crate) enum Return {
    /// No login was under way in this tab, and no answer came.
    Nothing,
    /// The answer to the login under way.
    Answered {
        pending: Pending,
        search: Zeroizing<String>,
    },
    /// An answer, but no login under way in this tab: started in another (Safari and
    /// the home-screen app have a storage each).
    Orphan,
    /// A login under way, and no answer: the account service did not come back. It
    /// shows a client id it does not know on its own page, so that id goes.
    NotBack { pending: Pending },
}

/// Takes the login under way out of `session` (once: it is removed whether it can be
/// read or not) and puts it with the answer the shell handed over, if any.
pub(crate) fn take_return(session: &dyn Kv, answer: Option<Zeroizing<String>>) -> Return {
    let pending = session
        .get(PENDING)
        .map(Zeroizing::new)
        .and_then(|text| serde_json::from_str::<Pending>(&text).ok());
    session.remove(PENDING);
    match (pending, answer) {
        (Some(pending), Some(search)) => Return::Answered { pending, search },
        (None, Some(_)) => Return::Orphan,
        (Some(pending), None) => Return::NotBack { pending },
        (None, None) => Return::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::super::kv::MemoryKv;
    use super::*;

    fn pending() -> Pending {
        Pending {
            homeserver: "https://matrix.example.org/".to_owned(),
            issuer: "https://account.example.org/".to_owned(),
            client_id: "01CLIENT".to_owned(),
            token_endpoint: "https://account.example.org/oauth2/token".to_owned(),
            redirect_uri: "https://app.example.org/matrix-rat/".to_owned(),
            state: "S7aTe".to_owned(),
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
            device_id: "DEVICEA".to_owned(),
            reauth: false,
            again: false,
        }
    }

    #[test]
    fn pkce_s256_is_rfc_7636_appendix_b() {
        // The appendix's 32 random octets, its verifier and its challenge.
        let octets = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212,
            37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let verifier = verifier(&octets);
        assert_eq!(verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            challenge(&verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        // A state: base64url without padding.
        let state = state(&[0xff; STATE_RANDOM]);
        assert_eq!(state.len(), 22);
        assert!(!state.contains(&['+', '/', '='][..]));
    }

    #[test]
    fn the_browser_login_is_offered_by_the_pages_origin() {
        assert_eq!(
            registration_kind("https:", "tylerstyle.github.io"),
            Some(Registration::Web)
        );
        assert_eq!(
            registration_kind("https:", "localhost"),
            Some(Registration::Web)
        );
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            assert_eq!(
                registration_kind("http:", host),
                Some(Registration::Native),
                "{host}"
            );
        }
        for host in [
            "192.168.1.20",
            "hpserver.lan",
            "127.0.0.2",
            "localhost.example.org",
        ] {
            assert_eq!(registration_kind("http:", host), None, "{host}");
        }
        assert_eq!(registration_kind("file:", ""), None);
    }

    #[test]
    fn https_is_required_where_secrets_go() {
        let url = |text: &str| Url::parse(text).unwrap();
        assert!(require_https(&url("https://account.example.org/token")));
        assert!(!require_https(&url("http://account.example.org/token")));
        assert!(!require_https(&url("http://localhost:8080/token")));
        assert!(https_or_loopback(&url("https://matrix.example.org/")));
        assert!(https_or_loopback(&url("http://127.0.0.1:8080/")));
        assert!(https_or_loopback(&url("http://[::1]:8080/")));
        assert!(https_or_loopback(&url("http://localhost/")));
        assert!(!https_or_loopback(&url("http://matrix.example.org/")));
        assert!(!https_or_loopback(&url("http://192.168.1.20:8008/")));
    }

    #[test]
    fn the_authorization_address_carries_the_login() {
        let endpoint = Url::parse("https://account.example.org/authorize?x=1").unwrap();
        let mut login = pending();
        let url = authorization_url(&endpoint, &login, None);
        assert_eq!(url.host_str(), Some("account.example.org"));
        let parameters = parameters(url.query().unwrap());
        let get = |name| values(&parameters, name).collect::<Vec<_>>();
        assert_eq!(get("x"), ["1"]);
        assert_eq!(get("response_type"), ["code"]);
        assert_eq!(get("response_mode"), ["query"]);
        assert_eq!(get("client_id"), ["01CLIENT"]);
        assert_eq!(get("redirect_uri"), ["https://app.example.org/matrix-rat/"]);
        assert_eq!(
            get("scope"),
            ["urn:matrix:client:api:* urn:matrix:client:device:DEVICEA"]
        );
        assert_eq!(get("state"), ["S7aTe"]);
        assert_eq!(
            get("code_challenge"),
            ["E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"]
        );
        assert_eq!(get("code_challenge_method"), ["S256"]);
        assert!(get("login_hint").is_empty());
        // The verifier itself never leaves the tab.
        assert!(!url.as_str().contains(&login.verifier));

        login.reauth = true;
        let url = authorization_url(&endpoint, &login, Some("@alice:example.org"));
        let again = super::parameters(url.query().unwrap());
        assert_eq!(
            values(&again, "login_hint").collect::<Vec<_>>(),
            ["mxid:@alice:example.org"]
        );
    }

    #[test]
    fn an_answer_is_a_state_with_a_code_or_an_error() {
        assert!(is_answer("?code=abc&state=xyz"));
        assert!(is_answer("state=xyz&code=abc"));
        assert!(is_answer("?error=access_denied&state=xyz"));
        assert!(!is_answer("?code=abc"));
        assert!(!is_answer("?state=xyz"));
        assert!(!is_answer("?demo"));
        assert!(!is_answer(""));
        assert!(!is_answer("?codes=1&states=2"));
    }

    #[test]
    fn the_answer_is_read_after_its_state_is_checked() {
        let Ok(Answer::Code(code)) = read_answer("?code=c0de%2Bx&state=S7aTe", "S7aTe") else {
            panic!("a code");
        };
        assert_eq!(code.as_str(), "c0de+x");
        // Another login's state, none, or two.
        for search in [
            "?code=c0de&state=other",
            "?code=c0de",
            "?code=c0de&state=S7aTe&state=S7aTe",
            "?code=c0de&state=s7ate",
        ] {
            assert_eq!(
                read_answer(search, "S7aTe").err(),
                Some(Unusable::OtherLogin),
                "{search}"
            );
        }
        // An error is named only for this login's state.
        assert_eq!(
            read_answer("?error=access_denied&state=other", "S7aTe").err(),
            Some(Unusable::OtherLogin)
        );
        let Ok(Answer::Refused(code)) = read_answer(
            "?error=access_denied&error_description=The+user+said+no&state=S7aTe",
            "S7aTe",
        ) else {
            panic!("a refusal");
        };
        assert_eq!(code, "access_denied");
        assert_eq!(
            refused_note(&code),
            "The login was not completed (access_denied); try again here."
        );
        // What the server put in its error code is cut to a code.
        let Ok(Answer::Refused(code)) = read_answer(
            "?error=%3Cb%3Ebad%3C%2Fb%3E%20%40alice&state=S7aTe",
            "S7aTe",
        ) else {
            panic!("a refusal");
        };
        assert_eq!(code, "bbadbalice");
        let long = format!("?error={}&state=S7aTe", "x".repeat(100));
        let Ok(Answer::Refused(code)) = read_answer(&long, "S7aTe") else {
            panic!("a refusal");
        };
        assert_eq!(code.len(), MAX_CODE);
        // No code, an empty one or two.
        for search in [
            "?state=S7aTe",
            "?code=&state=S7aTe",
            "?code=a&code=b&state=S7aTe",
        ] {
            assert_eq!(
                read_answer(search, "S7aTe").err(),
                Some(Unusable::NoCode),
                "{search}"
            );
        }
    }

    #[test]
    fn the_token_request_and_its_answers() {
        let body = token_request(&pending(), "c0de+x");
        let parameters = parameters(&body);
        let get = |name| values(&parameters, name).collect::<Vec<_>>();
        assert_eq!(get("grant_type"), ["authorization_code"]);
        assert_eq!(get("code"), ["c0de+x"]);
        assert_eq!(get("redirect_uri"), ["https://app.example.org/matrix-rat/"]);
        assert_eq!(get("client_id"), ["01CLIENT"]);
        assert_eq!(
            get("code_verifier"),
            ["dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"]
        );

        let granted = read_granted(
            r#"{"access_token":"at","refresh_token":"rt","token_type":"Bearer","expires_in":300}"#,
        )
        .unwrap();
        assert_eq!(granted.access_token, "at");
        assert_eq!(granted.refresh_token.as_deref(), Some("rt"));
        let granted = read_granted(r#"{"access_token":"at","refresh_token":""}"#).unwrap();
        assert_eq!(granted.refresh_token, None);
        assert!(read_granted(r#"{"access_token":"at","token_type":"mac"}"#).is_none());
        assert!(read_granted(r#"{"access_token":""}"#).is_none());
        assert!(read_granted(r#"{"refresh_token":"rt"}"#).is_none());
        assert!(read_granted("<html>").is_none());

        assert_eq!(
            read_refusal(r#"{"error":"invalid_grant","error_description":"used"}"#),
            Refusal::Other("invalid_grant".to_owned())
        );
        assert_eq!(
            read_refusal("Bad Gateway"),
            Refusal::Other("unknown".to_owned())
        );
    }

    #[test]
    fn the_notes_say_what_to_do_and_name_nothing_of_the_login() {
        // The orphan answer's note, as the design words it.
        assert_eq!(ORPHAN, "No OAuth login was started here; try again here.");
        for note in [ORPHAN, OTHER_LOGIN, INVALID_CLIENT, REGISTERING_AGAIN] {
            assert!(note.contains("again"), "{note}");
            for detail in ["code=", "state", "client_id", "http", "@", "{"] {
                assert!(!note.contains(detail), "{note}");
            }
        }
    }

    #[test]
    fn whoami_must_name_the_device_the_login_asked_for() {
        let user = read_whoami(
            r#"{"user_id":"@alice:example.org","device_id":"DEVICEA","is_guest":false}"#,
            "DEVICEA",
        )
        .unwrap();
        assert_eq!(user.as_str(), "@alice:example.org");
        assert!(read_whoami(r#"{"user_id":"@alice:example.org"}"#, "DEVICEA").is_ok());
        assert_eq!(
            read_whoami(
                r#"{"user_id":"@alice:example.org","device_id":"OTHER"}"#,
                "DEVICEA"
            )
            .err(),
            Some(NotWhoAmI::OtherDevice)
        );
        for body in [
            r#"{"user_id":"alice"}"#,
            r#"{"device_id":"DEVICEA"}"#,
            "[]",
            "",
        ] {
            assert_eq!(
                read_whoami(body, "DEVICEA").err(),
                Some(NotWhoAmI::Unreadable),
                "{body}"
            );
        }
    }

    #[test]
    fn invalid_client_drops_the_client_id_once() {
        let local = MemoryKv::default();
        let login = pending();
        remember_client(&local, &login.issuer, &login.redirect_uri, &login.client_id).unwrap();
        remember_client(&local, &login.issuer, "http://127.0.0.1:8080/", "LOCAL").unwrap();
        assert_eq!(
            read_refusal(r#"{"error":"invalid_client"}"#),
            Refusal::InvalidClient
        );
        forget_client(&local, &login.issuer, &login.redirect_uri, &login.client_id);
        // The next login registers anew; the other page's client stays.
        assert_eq!(
            cached_client(&local, &login.issuer, &login.redirect_uri),
            None
        );
        assert_eq!(
            cached_client(&local, &login.issuer, "http://127.0.0.1:8080/").as_deref(),
            Some("LOCAL")
        );
        // A newer registration is not dropped for an older id's refusal.
        remember_client(&local, &login.issuer, &login.redirect_uri, "NEWER").unwrap();
        forget_client(&local, &login.issuer, &login.redirect_uri, &login.client_id);
        assert_eq!(
            cached_client(&local, &login.issuer, &login.redirect_uri).as_deref(),
            Some("NEWER")
        );

        // The login starts again by itself once; the login started again does not.
        assert_eq!(after_invalid_client(&login), AfterInvalidClient::StartAgain);
        let again = Pending {
            again: true,
            ..pending()
        };
        assert_eq!(after_invalid_client(&again), AfterInvalidClient::GiveUp);
        // The mark goes over the redirect with the login (and a login written before
        // it existed reads as a first one).
        let session = MemoryKv::default();
        again.write(&session).unwrap();
        let Return::NotBack { pending: read } = take_return(&session, None) else {
            panic!("the login under way was not read back");
        };
        assert!(read.again);
        let old = r#"{"homeserver":"h","issuer":"i","client_id":"c","token_endpoint":"t",
            "redirect_uri":"r","state":"s","verifier":"v","device_id":"d"}"#;
        session.set(PENDING, old).unwrap();
        let Return::NotBack { pending: read } = take_return(&session, None) else {
            panic!("the older login under way was not read");
        };
        assert!(!read.again && !read.reauth);
        assert_eq!(after_invalid_client(&read), AfterInvalidClient::StartAgain);
    }

    #[test]
    fn the_client_cache_is_keyed_by_account_service_and_redirect_address() {
        let local = MemoryKv::default();
        let issuer = "https://account.example.org/";
        let released = "https://tylerstyle.github.io/matrix-rat/";
        let preview = "https://tylerstyle.github.io/matrix-rat/preview/";
        assert_eq!(cached_client(&local, issuer, released), None);
        remember_client(&local, issuer, released, "RELEASED").unwrap();
        remember_client(&local, issuer, preview, "PREVIEW").unwrap();
        remember_client(&local, "https://other.example.org/", released, "OTHER").unwrap();
        assert_eq!(
            cached_client(&local, issuer, released).as_deref(),
            Some("RELEASED")
        );
        assert_eq!(
            cached_client(&local, issuer, preview).as_deref(),
            Some("PREVIEW")
        );
        assert_eq!(
            cached_client(&local, "https://other.example.org/", released).as_deref(),
            Some("OTHER")
        );
        assert_ne!(client_key(issuer, released), client_key(issuer, preview));
        // A cache that cannot be read is empty, and is written anew.
        local.set(CLIENTS, "not json").unwrap();
        assert_eq!(cached_client(&local, issuer, released), None);
        remember_client(&local, issuer, released, "AGAIN").unwrap();
        assert_eq!(
            cached_client(&local, issuer, released).as_deref(),
            Some("AGAIN")
        );
        // The last one dropped removes the cache.
        forget_client(&local, issuer, released, "AGAIN");
        assert_eq!(local.get(CLIENTS), None);
    }

    #[test]
    fn a_page_start_takes_the_login_under_way_once() {
        let session = MemoryKv::default();
        let answer = || Some(Zeroizing::new("?code=c&state=S7aTe".to_owned()));

        // Nothing under way, nothing came.
        assert!(matches!(take_return(&session, None), Return::Nothing));

        // The answer to the login under way.
        pending().write(&session).unwrap();
        let Return::Answered {
            pending: got,
            search,
        } = take_return(&session, answer())
        else {
            panic!("answered");
        };
        assert_eq!(got.state, "S7aTe");
        assert_eq!(search.as_str(), "?code=c&state=S7aTe");
        // Single use: the same answer again is an orphan.
        assert_eq!(session.get(PENDING), None);
        assert!(matches!(take_return(&session, answer()), Return::Orphan));

        // A login under way that never came back: its client id goes from the cache.
        let local = MemoryKv::default();
        let login = pending();
        remember_client(&local, &login.issuer, &login.redirect_uri, &login.client_id).unwrap();
        login.write(&session).unwrap();
        let Return::NotBack { pending: lost } = take_return(&session, None) else {
            panic!("not back");
        };
        forget_client(&local, &lost.issuer, &lost.redirect_uri, &lost.client_id);
        assert_eq!(
            cached_client(&local, &login.issuer, &login.redirect_uri),
            None
        );
        assert_eq!(session.get(PENDING), None);

        // One that cannot be read is removed all the same.
        session.set(PENDING, "{").unwrap();
        assert!(matches!(take_return(&session, answer()), Return::Orphan));
        assert_eq!(session.get(PENDING), None);
    }
}
