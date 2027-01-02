//! Making the account's identity: the server wants the password for it, or an approval on a web page;
//! its answer is lost, or another app was faster. And whether an identity found at the next start is
//! the one that was made here.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::device_id;
use matrix_sdk::{AuthSession, Client};
use matrix_sdk_base::crypto::OlmMachine;
use serde_json::{Value, json};

use super::{Folder, Home, PASSWORD, Trip, makes_the_identity, me, serving};
use crate::matrix::crypto_handle::tests::session;
use crate::matrix::direct::Door;
use crate::matrix::recovery::tests::uploads;
use crate::matrix::spaces::fake;
use crate::matrix::sync_back::SyncBack;
use crate::matrix::verify::own_identity::UNPUBLISHED;
use crate::matrix::verify::status::{AskAgain, IdentityChecks, security, watch_security};
use crate::matrix::verify::{
    DeviceTrust, Identity, SET_UP_ELSEWHERE, Security, SetUpOutcome, set_up_cross_signing,
};
use crate::matrix::{MatrixEvent, RecoveryOutcome, recovery};

/// A client whose stores are in `dir`: the next one there goes on with what this one had.
/// `known`: the server knows the device itself already, before anything is set up.
async fn kept_in(dir: &std::path::Path, server: &str, known: bool) -> Client {
    let client = Client::builder()
        .homeserver_url(server)
        .sqlite_store(dir, None)
        .request_config(matrix_sdk::config::RequestConfig::new().disable_retry())
        .build()
        .await
        .unwrap();
    client
        .restore_session(session(me(), device_id!("OURS")))
        .await
        .unwrap();
    if known {
        client.sync_once(SyncSettings::default()).await.unwrap();
    }
    client
}

/// How this device stands as it starts, the account's keys just fetched.
async fn stands(client: &Client) -> (Identity, DeviceTrust, bool) {
    crate::matrix::direct::identity_now(client, me())
        .await
        .unwrap();
    says(client, &mut IdentityChecks::default()).await
}

/// What is said of it now.
async fn says(client: &Client, checks: &mut IdentityChecks) -> (Identity, DeviceTrust, bool) {
    let now = security(client, &Door::default(), me(), checks).await;
    (now.identity, now.device, now.replaced)
}

/// Sets encryption up here, from the one place or the other: whether it stopped for the
/// password.
async fn sets_up(client: &Client, with_recovery: bool, password: Option<&str>) -> bool {
    if with_recovery {
        let password = password.map(|password| password.to_owned().into());
        let outcome = recovery::set_up(client, password).await;
        matches!(outcome, RecoveryOutcome::NeedsPassword { .. })
    } else {
        let password = password.map(|password| password.to_owned().into());
        let outcome = set_up_cross_signing(client, password).await;
        matches!(outcome, SetUpOutcome::NeedsPassword { .. })
    }
}

/// The same, for what the user is shown: what it wants, or nothing if it is done.
async fn wants(client: &Client, with_recovery: bool, password: Option<&str>) -> Option<Wants> {
    let password = password.map(|password| password.to_owned().into());
    if with_recovery {
        match recovery::set_up(client, password).await {
            // (What comes after the identity, this server does not have.)
            RecoveryOutcome::Done { .. } | RecoveryOutcome::Failed(_) => None,
            RecoveryOutcome::NeedsPassword { .. } => Some(Wants::Password),
            RecoveryOutcome::Web { url } => Some(Wants::Approval(url)),
            other => panic!("{other:?}"),
        }
    } else {
        match set_up_cross_signing(client, password).await {
            SetUpOutcome::Done => None,
            SetUpOutcome::NeedsPassword { .. } => Some(Wants::Password),
            SetUpOutcome::Web { url } => Some(Wants::Approval(url)),
            SetUpOutcome::Failed(why) => panic!("{why}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Wants {
    Password,
    Approval(Option<String>),
}

/// A client signed in by the browser, at an account service.
async fn by_the_browser(dir: &std::path::Path, server: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(server)
        .sqlite_store(dir, None)
        .request_config(matrix_sdk::config::RequestConfig::new().disable_retry())
        .build()
        .await
        .unwrap();
    let AuthSession::Matrix(MatrixSession { meta, tokens }) = session(me(), device_id!("OURS"))
    else {
        panic!("another kind of session");
    };
    let session = OAuthSession {
        client_id: ClientId::new("rat".to_owned()),
        user: UserSession { meta, tokens },
    };
    client.restore_session(session).await.unwrap();
    client
}

/// The password of an account that logged in at its account service is for that service alone:
/// it is not asked for, whatever the server offers, nor sent.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_of_an_account_service_is_never_asked_for_its_password() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("by-the-browser");
        let client = by_the_browser(&dir.0, &server.url).await;
        for password in [None, Some(PASSWORD)] {
            let now = wants(&client, with_recovery, password).await;
            assert_eq!(now, Some(Wants::Approval(None)), "{with_recovery}");
        }
        for request in server.requests() {
            assert!(!request.body.contains(PASSWORD), "{}", request.path);
        }
        // One that logged in with a password is.
        let dir = Folder::new("with-a-password");
        let client = kept_in(&dir.0, &server.url, true).await;
        let now = wants(&client, with_recovery, None).await;
        assert_eq!(now, Some(Wants::Password), "{with_recovery}");
        assert_eq!(wants(&client, with_recovery, Some(PASSWORD)).await, None);
        assert!(!home.lock().unwrap().identity.is_empty());
    }
}

/// The server takes an approval on the account's web page and nothing else: the user is shown
/// that page, or that there is none, and not asked for a password that cannot do it. Once it is
/// approved, it goes on from there.
#[tokio::test(flavor = "multi_thread")]
async fn where_only_an_approval_counts_no_password_is_asked_for() {
    const PAGE: &str = "https://account.example.org/approve";
    let long = format!("{PAGE}?{}", "x".repeat(3000));
    let named = |url: &str| {
        json!({
            "flows": [{ "stages": ["m.oauth"] }],
            "params": { "m.oauth": { "url": url } },
            "session": "uia-session",
        })
    };
    let single_sign_on = json!({
        "flows": [{ "stages": ["m.login.sso"] }],
        "params": {},
        "session": "uia-session",
    });
    let cases = [
        (named(PAGE), Some(PAGE.to_owned())),
        (named("file:///etc/passwd"), None),
        (named(&long), None),
        (single_sign_on, None),
    ];
    for (ways, page) in cases {
        for with_recovery in [false, true] {
            let home = Arc::new(Mutex::new(Home::default()));
            home.lock().unwrap().wants_approval = Some(ways.clone());
            let server = serving(&home).await;
            let dir = Folder::new("approval");
            let client = kept_in(&dir.0, &server.url, true).await;
            for _ in 0..2 {
                let now = wants(&client, with_recovery, None).await;
                assert_eq!(now, Some(Wants::Approval(page.clone())));
            }
            home.lock().unwrap().wants_approval = None;
            assert_eq!(wants(&client, with_recovery, None).await, None);
            let (identity, ..) = stands(&client).await;
            assert_eq!(identity, Identity::Present);
        }
    }
}

/// What a server names that takes an approval on `page`, or on a page it does not say.
fn approval_at(page: Option<&str>) -> Value {
    let params = match page {
        Some(page) => json!({ "m.oauth": { "url": page } }),
        None => json!({}),
    };
    json!({ "flows": [{ "stages": ["m.oauth"] }], "params": params })
}

/// A client that logged in at the account service, or one with a password.
async fn logged_in(by_service: bool, dir: &std::path::Path, server: &str) -> Client {
    if by_service {
        by_the_browser(dir, server).await
    } else {
        kept_in(dir, server, true).await
    }
}

/// How the uploads of an identity were let through or not: the kind of each, and that they are
/// all of the same identity.
fn kinds(server: &fake::Server) -> Vec<Option<String>> {
    let sent = uploads(server);
    for upload in &sent {
        assert_eq!(upload["master_key"], sent[0]["master_key"]);
    }
    let kind = |upload: &Value| upload["auth"]["type"].as_str().map(str::to_owned);
    sent.iter().map(kind).collect()
}

/// An approval counts for the server when the upload says that there is one. So that is tried
/// whenever the server offers it: before the user approved anything it changes nothing, and
/// after that the identity gets out. The password is not sent, even if there is one.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_identity_is_uploaded_with_its_approval() {
    const PAGE: &str = "https://account.example.org/approve";
    let round = || [None, Some("m.oauth".to_owned())];
    for (with_recovery, by_service) in [(false, false), (false, true), (true, false), (true, true)]
    {
        let which = format!("with recovery: {with_recovery}, by the browser: {by_service}");
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_approval = Some(approval_at(Some(PAGE)));
        let server = serving(&home).await;
        let dir = Folder::new("with-its-approval");
        let client = logged_in(by_service, &dir.0, &server.url).await;
        for password in [None, Some(PASSWORD)] {
            let now = wants(&client, with_recovery, password).await;
            assert_eq!(now, Some(Wants::Approval(Some(PAGE.to_owned()))), "{which}");
            let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
            assert_eq!(stands(&client).await, not_there, "{which}");
        }
        assert_eq!(kinds(&server), [round(), round()].concat(), "{which}");

        home.lock().unwrap().approved = true;
        let now = wants(&client, with_recovery, Some(PASSWORD)).await;
        assert_eq!(now, None, "{which}");
        assert_eq!(
            kinds(&server),
            [round(), round(), round()].concat(),
            "{which}"
        );
        assert!(!home.lock().unwrap().approved, "{which}");
        let verified = (Identity::Present, DeviceTrust::Verified, false);
        assert_eq!(stands(&client).await, verified, "{which}");
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None, "{which}");
        for request in server.requests() {
            assert!(
                !request.body.contains(PASSWORD),
                "{which}: {}",
                request.path
            );
        }
    }
}

/// A server that does not offer to take an approval is not told of one: what it said stands.
#[tokio::test(flavor = "multi_thread")]
async fn no_approval_is_claimed_where_the_server_offers_none() {
    let password = "m.login.password".to_owned();
    let ways = [
        // (The last: whether the password is the way for a login that has one.)
        (json!([{ "stages": ["m.login.password"] }]), true),
        (json!([{ "stages": ["m.login.sso"] }]), false),
        (json!([]), false),
        // The approval alone does not do it.
        (
            json!([{ "stages": ["m.oauth", "m.login.email.identity"] }]),
            false,
        ),
    ];
    for (flows, takes_password) in ways {
        for with_recovery in [false, true] {
            for by_service in [false, true] {
                let which = format!("{flows}, {with_recovery}, {by_service}");
                let home = Arc::new(Mutex::new(Home::default()));
                home.lock().unwrap().wants_approval = Some(json!({ "flows": flows }));
                let server = serving(&home).await;
                let dir = Folder::new("offers-none");
                let client = logged_in(by_service, &dir.0, &server.url).await;
                let now = wants(&client, with_recovery, None).await;
                let asks = takes_password && !by_service;
                let wanted = if asks {
                    Wants::Password
                } else {
                    Wants::Approval(None)
                };
                assert_eq!(now, Some(wanted), "{which}");
                assert_eq!(kinds(&server), [None], "{which}");
                // With the password as well, where that is the way.
                let _ = wants(&client, with_recovery, Some(PASSWORD)).await;
                let with_it = [None, None, Some(password.clone())];
                let sent = if asks { &with_it[..] } else { &with_it[..2] };
                assert_eq!(kinds(&server), sent, "{which}");
            }
        }
    }
}

/// A server that takes the one or the other: whoever logged in with a password is asked for
/// that, and whoever logged in at the account service approves it there.
#[tokio::test(flavor = "multi_thread")]
async fn where_both_count_the_login_says_which() {
    let both = json!({
        "flows": [{ "stages": ["m.login.password"] }, { "stages": ["m.oauth"] }],
        "params": {},
    });
    let (password, approval) = ("m.login.password".to_owned(), "m.oauth".to_owned());
    for with_recovery in [false, true] {
        for by_service in [false, true] {
            let home = Arc::new(Mutex::new(Home::default()));
            home.lock().unwrap().wants_approval = Some(both.clone());
            let server = serving(&home).await;
            let dir = Folder::new("the-one-or-the-other");
            let client = logged_in(by_service, &dir.0, &server.url).await;
            let now = wants(&client, with_recovery, None).await;
            let again = wants(&client, with_recovery, Some(PASSWORD)).await;
            // (This server knows no right password.)
            if by_service {
                assert_eq!(now, Some(Wants::Approval(None)));
                assert_eq!(again, Some(Wants::Approval(None)));
                let sent = [None, Some(approval.clone()), None, Some(approval.clone())];
                assert_eq!(kinds(&server), sent);
            } else {
                assert_eq!(now, Some(Wants::Password));
                assert_eq!(again, Some(Wants::Password));
                assert_eq!(kinds(&server), [None, None, Some(password.clone())]);
            }
        }
    }
}

/// The identity was approved, and then something else went wrong: that is said, and no page
/// is shown. Whether it got out is not known until the server is asked the next time, which
/// goes on with the same identity.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_after_the_approval_is_not_taken_for_a_refusal() {
    let approval = || Some("m.oauth".to_owned());
    for trip in [Trip::Before, Trip::After] {
        for with_recovery in [false, true] {
            let which = format!("{trip:?}, with recovery: {with_recovery}");
            let home = Arc::new(Mutex::new(Home::default()));
            {
                let mut home = home.lock().unwrap();
                home.wants_approval = Some(approval_at(None));
                (home.approved, home.trips) = (true, Some(trip));
            }
            let server = serving(&home).await;
            let dir = Folder::new("after-the-approval");
            let client = by_the_browser(&dir.0, &server.url).await;
            let failed = if with_recovery {
                matches!(
                    recovery::set_up(&client, None).await,
                    RecoveryOutcome::Failed(_)
                )
            } else {
                matches!(
                    set_up_cross_signing(&client, None).await,
                    SetUpOutcome::Failed(_)
                )
            };
            assert!(failed, "{which}");
            assert_eq!(kinds(&server), [None, approval()], "{which}");
            let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
            assert!(mark.unwrap().is_some(), "{which}");

            assert_eq!(wants(&client, with_recovery, None).await, None, "{which}");
            let sent = match trip {
                Trip::Before => vec![None, approval(), None, approval()],
                // The server has it: found out by asking.
                Trip::After => vec![None, approval()],
            };
            assert_eq!(kinds(&server), sent, "{which}");
            let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
            assert_eq!(mark.unwrap(), None, "{which}");
            let (identity, _, replaced) = stands(&client).await;
            assert_eq!((identity, replaced), (Identity::Present, false), "{which}");
        }
    }
}

/// An identity was made here, and the server did not take it; then another app made the
/// account's. That one replaces nothing: no device ever had the first. This also holds when
/// matrix-rat was closed in between.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_never_got_out_was_not_replaced() {
    for (with_recovery, known) in [(false, true), (true, true), (false, false)] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("never-out");
        let client = kept_in(&dir.0, &server.url, known).await;
        assert!(sets_up(&client, with_recovery, None).await);
        // Asked again, it is not said to be done.
        assert!(sets_up(&client, with_recovery, None).await);
        let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_there, "device known: {known}");
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, true).await;
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_verified);
        assert_eq!(stands(&client).await, not_verified);

        // That is once: the one there is now is verified, and then replaced.
        let own = client.encryption().get_user_identity(me()).await;
        own.unwrap().unwrap().verify().await.unwrap();
        let third = OlmMachine::new(me(), device_id!("THIRD")).await;
        makes_the_identity(&third, &home).await;
        let (_, _, replaced) = stands(&client).await;
        assert!(replaced, "with recovery: {with_recovery}");
    }
}

/// The server took it in the end: from then on it is the account's, and its replacement is one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_got_out_with_the_password_counts() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("out-after-all");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        assert!(!sets_up(&client, with_recovery, Some(PASSWORD)).await);
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, true).await;
        let (_, _, replaced) = stands(&client).await;
        assert!(replaced, "with recovery: {with_recovery}");
    }
}

/// The state is asked for as matrix-rat starts, before a sync has brought anything: what the
/// server has is told apart by its key then, not by there being one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_of_another_app_is_not_taken_for_the_one_made_here() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("another-one");
        // Its keys go up with the signature of the identity then, and come back so: only that
        // the identity did not get out says that it is not verified.
        let client = kept_in(&dir.0, &server.url, false).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let not_there = (Identity::Missing, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_there);
        let device = client.encryption().get_own_device().await.unwrap();
        assert!(device.unwrap().is_cross_signed_by_owner());
        drop(client);

        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let client = kept_in(&dir.0, &server.url, false).await;
        let mut checks = IdentityChecks::default();
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(says(&client, &mut checks).await, not_verified, "at first");
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(says(&client, &mut checks).await, not_verified, "synced");
    }
}

/// The server took the identity, and matrix-rat ended before that was noted: it is known by its
/// key at the next start.
#[tokio::test(flavor = "multi_thread")]
async fn the_identity_made_here_is_known_by_its_key() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("known-by-its-key");
    let client = kept_in(&dir.0, &server.url, true).await;
    assert!(!sets_up(&client, false, None).await);
    let store = client.state_store();
    store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
    drop(client);

    let client = kept_in(&dir.0, &server.url, false).await;
    let verified = (Identity::Present, DeviceTrust::Verified, false);
    let mut checks = IdentityChecks::default();
    assert_eq!(says(&client, &mut checks).await, verified);
    let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
    assert_eq!(mark.unwrap(), None);
}

/// What the user hears of `client` while `home` is down at first, until `there`. It is asked again
/// by the clock, or only as the sync is back.
async fn hears(
    client: Client,
    home: &Mutex<Home>,
    by_the_clock: bool,
    there: impl Fn(&Security) -> bool,
) -> Vec<Security> {
    home.lock().unwrap().down = true;
    let (tx, mut events) = crate::matrix::matrix_event_channel();
    let sync_back = SyncBack::default();
    let again = AskAgain {
        returns: sync_back.returns(),
        every: Duration::from_millis(if by_the_clock { 100 } else { 3_600_000 }),
    };
    let watching = tokio::spawn(watch_security(
        client,
        Door::default(),
        tx,
        Arc::default(),
        Arc::default(),
        crate::matrix::own_keys::Found::new(Arc::default(), Arc::default()),
        again,
    ));
    let mut said: Vec<Security> = Vec::new();
    let end = async {
        while !said.last().is_some_and(&there) {
            if let Some(MatrixEvent::Security(now)) = events.recv().await {
                said.push(now);
                // (What wakes it at the start anyway is over by then.)
                tokio::time::sleep(Duration::from_millis(500)).await;
                home.lock().unwrap().down = false;
                if !by_the_clock {
                    sync_back.tell();
                }
            }
        }
    };
    let end = tokio::time::timeout(Duration::from_secs(20), end).await;
    watching.abort();
    assert!(end.is_ok(), "{said:?}");
    said
}

/// The server cannot be asked at the start whether it has the identity: nothing is said of this
/// device until it can.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_is_not_called_verified_before_the_server_could_be_asked() {
    for by_the_clock in [true, false] {
        let home = Arc::new(Mutex::new(Home::default()));
        let server = serving(&home).await;
        let dir = Folder::new("asked-later");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(!sets_up(&client, false, None).await);
        let store = client.state_store();
        store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
        let verified = |now: &Security| now.device == DeviceTrust::Verified;
        let said = hears(client, &home, by_the_clock, verified).await;
        let mut said: Vec<_> = said.iter().map(|now| (now.device, now.identity)).collect();
        said.dedup();
        let unknown = (DeviceTrust::Unknown, Identity::Unknown);
        assert_eq!(said, [unknown, (DeviceTrust::Verified, Identity::Present)]);
    }
}

/// The same where nothing is known of an identity: it is asked for again, too.
#[tokio::test(flavor = "multi_thread")]
async fn whether_there_is_an_identity_is_asked_until_the_server_answers() {
    for by_the_clock in [true, false] {
        let home = Arc::new(Mutex::new(Home::default()));
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let server = serving(&home).await;
        let dir = Folder::new("asked-until");
        let client = kept_in(&dir.0, &server.url, false).await;
        let known = |now: &Security| now.identity != Identity::Unknown;
        let said = hears(client, &home, by_the_clock, known).await;
        assert_eq!(said.first().unwrap().identity, Identity::Unknown);
        assert_eq!(said.last().unwrap().identity, Identity::Present);
    }
}

/// Another app made the account's identity while ours waited for the password: it stays the
/// account's, and it is said that there is one.
#[tokio::test(flavor = "multi_thread")]
async fn setting_up_goes_not_over_what_another_app_made() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("not-over-another");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        let password = || Some(PASSWORD.to_owned().into());
        let said = if with_recovery {
            match recovery::set_up(&client, password()).await {
                RecoveryOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        } else {
            match set_up_cross_signing(&client, password()).await {
                SetUpOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(said, SET_UP_ELSEWHERE);
        {
            let home = home.lock().unwrap();
            assert_eq!(home.identity["master_keys"]["keys"], theirs);
            assert!(home.data.is_empty(), "nothing of ours is kept there");
        }
        let (identity, _, replaced) = stands(&client).await;
        assert_eq!((identity, replaced), (Identity::Present, false));
    }
}

/// How often `server` was asked for what `path` ends with.
fn asked(server: &fake::Server, path: &str) -> usize {
    let requests = server.requests();
    let same = requests
        .iter()
        .filter(|request| request.path.ends_with(path));
    same.count()
}

/// While the server does not say what it has, nothing is uploaded: another app may have made
/// the account's identity.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_set_up_while_the_server_does_not_say_what_it_has() {
    for (with_recovery, password) in [
        (false, None),
        (false, Some(PASSWORD)),
        (true, None),
        (true, Some(PASSWORD)),
    ] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("not-asked");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        home.lock().unwrap().keeps_quiet = true;
        let before = asked(&server, "/keys/device_signing/upload");
        let password = password.map(|password| password.to_owned().into());
        let failed = if with_recovery {
            let outcome = recovery::set_up(&client, password).await;
            matches!(outcome, RecoveryOutcome::Failed(_))
        } else {
            let outcome = set_up_cross_signing(&client, password).await;
            matches!(outcome, SetUpOutcome::Failed(_))
        };
        assert!(failed, "with recovery: {with_recovery}");
        assert_eq!(asked(&server, "/keys/device_signing/upload"), before);
        let there = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        assert_eq!(there, theirs);
    }
}

/// The identity made here got out, and the answer was lost: with the password it is not
/// uploaded once more.
#[tokio::test(flavor = "multi_thread")]
async fn what_got_out_is_not_uploaded_again() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("not-again");
    let client = kept_in(&dir.0, &server.url, true).await;
    assert!(!sets_up(&client, false, None).await);
    for marked in [true, false] {
        if marked {
            let store = client.state_store();
            store.set_custom_value(UNPUBLISHED, vec![1]).await.unwrap();
        }
        let before = asked(&server, "/keys/device_signing/upload");
        let password = Some(PASSWORD.to_owned().into());
        let outcome = set_up_cross_signing(&client, password).await;
        assert!(matches!(outcome, SetUpOutcome::Done), "{outcome:?}");
        assert_eq!(asked(&server, "/keys/device_signing/upload"), before);
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None);
    }
}

/// While the password was awaited, another app made the account's identity, and a sync brought
/// it: ours is forgotten by then, and the password still does not put one over it.
#[tokio::test(flavor = "multi_thread")]
async fn the_password_comes_after_another_app_was_noticed() {
    for with_recovery in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("noticed");
        let client = kept_in(&dir.0, &server.url, true).await;
        assert!(sets_up(&client, with_recovery, None).await);
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let theirs = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        let not_verified = (Identity::Present, DeviceTrust::Unverified, false);
        assert_eq!(stands(&client).await, not_verified);
        let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
        assert_eq!(mark.unwrap(), None);

        let password = Some(PASSWORD.to_owned().into());
        let said = if with_recovery {
            match recovery::set_up(&client, password).await {
                RecoveryOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        } else {
            match set_up_cross_signing(&client, password).await {
                SetUpOutcome::Failed(said) => said,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(said, SET_UP_ELSEWHERE);
        let there = home.lock().unwrap().identity["master_keys"]["keys"].clone();
        assert_eq!(there, theirs);
    }
}

/// The first time on a new account, nothing is asked before the upload that could fail.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_time_is_not_asked_about() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("first-time");
    let client = kept_in(&dir.0, &server.url, true).await;
    let before = server.requests().len();
    assert!(!sets_up(&client, false, None).await);
    let requests = server.requests().split_off(before);
    let upload = requests
        .iter()
        .position(|request| request.path.ends_with("/keys/device_signing/upload"))
        .expect("the upload");
    let queries = |request: &&fake::Request| request.path.ends_with("/keys/query");
    // The SDK's own look at who there is.
    assert_eq!(requests[..upload].iter().filter(queries).count(), 1);
}

/// What the server has of the identity made here is asked once for one status, and that answer
/// is what both the device and the identity go by.
#[tokio::test(flavor = "multi_thread")]
async fn one_answer_says_how_the_device_and_the_identity_stand() {
    use DeviceTrust as D;
    use Identity as I;
    // Whether the server knew the device before counts for whether it is signed.
    for known in [false, true] {
        let home = Arc::new(Mutex::new(Home::default()));
        home.lock().unwrap().wants_password = true;
        let server = serving(&home).await;
        let dir = Folder::new("one-answer");
        let client = kept_in(&dir.0, &server.url, known).await;
        assert!(sets_up(&client, false, None).await);
        // (The device comes back as it is there.)
        stands(&client).await;

        let once = async |checks: &mut IdentityChecks| {
            let before = asked(&server, "/keys/query");
            let now = security(&client, &Door::default(), me(), checks).await;
            let asked = asked(&server, "/keys/query") - before;
            (now, asked)
        };
        home.lock().unwrap().down = true;
        let mut checks = IdentityChecks::default();
        let (now, times) = once(&mut checks).await;
        let device = if known { D::Unverified } else { D::Unknown };
        assert_eq!((now.device, now.identity), (device, I::Unknown));
        assert_eq!(times, 1, "not answered; device known: {known}");
        home.lock().unwrap().down = false;
        let (now, times) = once(&mut checks).await;
        assert_eq!((now.device, now.identity), (D::Unverified, I::Missing));
        assert_eq!(times, 1, "none there; device known: {known}");

        // Another app's: what this device holds signs nothing for that one.
        let other = OlmMachine::new(me(), device_id!("OTHER")).await;
        makes_the_identity(&other, &home).await;
        let (now, times) = once(&mut checks).await;
        assert_eq!((now.device, now.identity), (D::Unverified, I::Present));
        assert!(!now.signing_keys && !now.master_key && !now.replaced);
        assert_eq!(times, 2, "it is fetched, too; device known: {known}");
        let (again, times) = once(&mut checks).await;
        assert_eq!((again.device, again.identity), (now.device, now.identity));
        assert!(!again.signing_keys && !again.replaced);
        assert_eq!(times, 0, "that is settled; device known: {known}");
    }
}

/// No identity was made at all, since the server could not be asked first: then there is none
/// that waits to get out.
#[tokio::test(flavor = "multi_thread")]
async fn an_attempt_that_made_nothing_leaves_no_note() {
    let home = Arc::new(Mutex::new(Home::default()));
    let server = serving(&home).await;
    let dir = Folder::new("made-nothing");
    let client = kept_in(&dir.0, &server.url, true).await;
    home.lock().unwrap().down = true;
    let outcome = set_up_cross_signing(&client, None).await;
    assert!(matches!(outcome, SetUpOutcome::Failed(_)), "{outcome:?}");
    let made = client.encryption().get_user_identity(me()).await.unwrap();
    assert!(made.is_none());
    let mark = client.state_store().get_custom_value(UNPUBLISHED).await;
    assert_eq!(mark.unwrap(), None);
}
