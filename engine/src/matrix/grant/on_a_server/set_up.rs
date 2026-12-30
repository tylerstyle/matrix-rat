//! Encryption is set up by a session that logged in at the account service: that service
//! has the account's password, so nobody is asked for it here.
//!
//! These need a server with OAuth (`scripts/dev-homeserver.sh tuwunel-oidc` or
//! `continuwuity-oauth`), and skip themselves elsewhere.

use matrix_sdk::authentication::oauth::ClientRegistrationData;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::ruma::api::client::uiaa::AuthType;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::utils::local_server::LocalServerBuilder;
use zeroize::Zeroizing;

use super::*;
use crate::matrix::recovery::tests::answer_and_status;
use crate::matrix::recovery::{NotPublished, RecoveryOutcome, publish};
use crate::matrix::verify::{OnServer, on_server};
use crate::matrix::{DeviceTrust, RecoveryStatus, Security, SetUpOutcome, VerifyCmd};

/// The person approves a new identity on the page the server named.
async fn approves(url: Option<String>, name: &str, password: &str) {
    let url = url.expect("the server names no page for it");
    let page = Browser::new(name, password).visit(&url).await;
    assert!(page.to_lowercase().contains("approved"), "{page}");
}

/// Encryption as the settings set it up: no password, whatever the server wants; and if it
/// wants an approval, "Try again" goes on after that.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_login_by_the_browser_sets_encryption_up_without_a_password() {
    trace();
    if !offers_oauth().await {
        return;
    }
    let (name, password, root, a, mut events) = without_keys("ratoset").await;
    let (mut approved, mut done, mut verified) = (0, false, false);
    while !(done && verified) {
        if !done {
            a.send(MatrixCmd::Verification(VerifyCmd::SetUp { password: None }));
        }
        let mut outcome = None;
        // The two pieces of news may come in either order.
        wait_for(&mut events, "set-up, and a verified session", |e| {
            match e {
                MatrixEvent::CrossSigningSetUp(how) => outcome = Some(how.clone()),
                MatrixEvent::Security(s) => {
                    verified = s.device == DeviceTrust::Verified
                        && s.identity == Identity::Present
                        && s.signing_keys;
                }
                _ => {}
            }
            outcome.is_some() || (done && verified)
        })
        .await;
        match outcome {
            None => {}
            Some(SetUpOutcome::Done) => done = true,
            Some(SetUpOutcome::Web { url }) if approved == 0 => {
                approves(url, &name, &password).await;
                approved += 1;
            }
            Some(other) => panic!("after {approved} approvals: {other:?}"),
        }
    }
    eprintln!("approvals the server wanted for the first identity: {approved}");
    log_out(a, events).await;
    let _ = std::fs::remove_dir_all(root);
}

/// The same with the backup and its recovery key, which makes the identity on the way.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn a_login_by_the_browser_sets_recovery_up_without_a_password() {
    trace();
    if !offers_oauth().await {
        return;
    }
    let (name, password, root, a, mut events) = without_keys("ratorec").await;
    let (mut approved, mut status) = (0, None);
    loop {
        let request = approved + 1;
        a.send(MatrixCmd::Devices(DevicesCmd::SetUpRecovery {
            request,
            password: None,
        }));
        match answer_and_status(&mut events, request, &mut status).await {
            RecoveryOutcome::Done { .. } => break,
            RecoveryOutcome::Web { url } if approved == 0 => approves(url, &name, &password).await,
            other => panic!("after {approved} approvals: {other:?}"),
        }
        approved += 1;
    }
    eprintln!("approvals the server wanted for the first identity: {approved}");
    let ready = |s: &Security| {
        s.device == DeviceTrust::Verified && s.signing_keys && s.recovery == RecoveryStatus::Ready
    };
    // The status is told once, as it changes: that can be before the answer.
    if !status.as_ref().is_some_and(ready) {
        wait_for(
            &mut events,
            "a verified session with recovery",
            |e| matches!(e, MatrixEvent::Security(s) if ready(s)),
        )
        .await;
    }
    log_out(a, events).await;
    let _ = std::fs::remove_dir_all(root);
}

/// A plain client that logs in by the browser, as this app does.
async fn plain_browser_login(name: &str, password: &str) -> Client {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .handle_refresh_tokens()
        .build()
        .await
        .expect("a client");
    let (back, redirect) = LocalServerBuilder::new().spawn().await.expect("a server");
    let metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![crate::matrix::auth::registered_loopback(&back)],
        }],
        Localized::new(Url::parse("https://example.org/").expect("an address"), []),
    );
    let registration = ClientRegistrationData::new(Raw::new(&metadata).expect("metadata as JSON"));
    let oauth = client.oauth();
    let login = oauth
        .login(back, None, Some(registration), None)
        .build()
        .await
        .expect("a login page");
    let mut browser = Browser::new(name, password);
    let (_, query) = tokio::join!(browser.visit(login.url.as_str()), redirect);
    let query = query.expect("the browser came back");
    oauth
        .finish_login(query.into())
        .await
        .expect("the login by the browser");
    client
        .sync_once(SyncSettings::default())
        .await
        .expect("first sync");
    client
}

/// A server that wants an approval before it takes an identity: once the page says that it is
/// approved, the same identity gets out. (Both servers take the first one of an account as it
/// is, so the account has another here, which the approval lets go. The app itself stops
/// before this, as it never puts one over another.)
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn an_identity_is_taken_once_it_is_approved_and_no_password_is_sent_for_it() {
    trace();
    if !offers_oauth().await {
        return;
    }
    let (name, password) = new_account("ratoapprove").await;
    let other = plain_login(&name, &password).await;
    let first = other.encryption().bootstrap_cross_signing(None).await;
    first.expect("the server takes the first identity as it is");

    let client = plain_browser_login(&name, &password).await;
    let me = client.user_id().expect("logged in").to_owned();
    let there = on_server(&client, &crate::matrix::direct::Door::default(), &me).await;
    assert!(matches!(there, Ok(OnServer::Another)));
    // Not with the password either, although it is the right one.
    let mut page = None;
    for given in [None, Some(Zeroizing::new(password.clone()))] {
        let with = given.is_some();
        match publish(&client, &me, given, true).await {
            Err(NotPublished::Web { url }) => page = url,
            Err(NotPublished::NeedsPassword { .. }) => panic!("asked for the password: {with}"),
            Err(NotPublished::Failed(err)) => panic!("{err}"),
            Ok(()) => panic!("taken without an approval, with a password: {with}"),
        }
    }
    let refused = client.encryption().bootstrap_cross_signing(None).await;
    let refused = refused.expect_err("taken without an approval");
    let wants = &refused.as_uiaa_response().expect("what it wants").flows;
    let an_approval = wants
        .iter()
        .any(|flow| flow.stages.contains(&AuthType::OAuth));
    approves(page, &name, &password).await;
    match (publish(&client, &me, None, true).await, an_approval) {
        (Ok(()), true) => {
            let there = on_server(&client, &crate::matrix::direct::Door::default(), &me).await;
            assert!(matches!(there, Ok(OnServer::Ours)));
        }
        // Tuwunel 2.1 has the page, but this request goes through with the password alone,
        // which is not asked for here.
        (Err(NotPublished::Web { .. }), false) => eprintln!("this server wants the password"),
        (Ok(()), false) => panic!("the approval counts here, too: this test is out of date"),
        (Err(NotPublished::Web { .. }), true) => panic!("the approval does not count"),
        (Err(NotPublished::NeedsPassword { .. }), _) => panic!("asked for the password after it"),
        (Err(NotPublished::Failed(err)), _) => panic!("{err}"),
    }
    let _ = other.logout().await;
    let _ = client.logout().await;
}
