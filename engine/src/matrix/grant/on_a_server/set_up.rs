//! Encryption is set up by a session that logged in at the account service: that service
//! has the account's password, so nobody is asked for it here.
//!
//! These need a server with OAuth (`scripts/dev-homeserver.sh tuwunel-oidc` or
//! `continuwuity-oauth`), and skip themselves elsewhere.

use super::*;
use crate::matrix::recovery::RecoveryOutcome;
use crate::matrix::recovery::tests::answer_and_status;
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
