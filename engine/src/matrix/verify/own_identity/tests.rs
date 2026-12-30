use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use crate::matrix::MatrixEvent;
use crate::matrix::verify::SetUpOutcome;

/// The browser gives no request up by itself.
#[tokio::test(start_paused = true)]
async fn setting_encryption_up_is_given_up_when_the_server_never_answers() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let looking = std::future::ready(());
    let setting_up = super::set_up(tx, Arc::default(), std::future::pending(), looking);
    tokio::time::timeout(Duration::from_secs(3_600), setting_up)
        .await
        .expect("not answered");
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(why)))
            if why.starts_with("It is not known whether encryption was set up")
    ));
}

/// The server has the identity by then: "could not" would be wrong.
#[tokio::test(start_paused = true)]
async fn encryption_that_was_set_up_is_told_as_done_whatever_becomes_of_the_look_after_it() {
    let looks: [futures::future::LocalBoxFuture<'_, ()>; 2] = [
        Box::pin(std::future::pending()),
        Box::pin(async { panic!("a secret key") }),
    ];
    for looking in looks {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let made = std::future::ready(SetUpOutcome::Done);
        let setting_up = super::set_up(tx, Arc::default(), made, looking);
        let told = tokio::time::timeout(Duration::from_secs(3_600), setting_up).await;
        assert!(told.is_ok(), "not answered");
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done))
        ));
        assert!(rx.try_recv().is_err(), "told once");
    }
}

/// A panic inside `VerifyCmd::SetUp` emits `CrossSigningSetUp(Failed)` and
/// nudges `refresh` so `verify.setting_up` never wedges.
#[tokio::test]
async fn panicking_verify_set_up_emits_failed_and_notifies_refresh() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let refresh = Arc::new(Notify::new());
    let notified = refresh.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let making = async { panic!("synthetic verify set_up panic") };
    let looking = std::future::ready(());
    super::set_up(tx, Arc::clone(&refresh), making, looking).await;

    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Failed(_)))
    ));
    tokio::time::timeout(Duration::from_millis(100), notified)
        .await
        .expect("refresh must be notified on verify::set_up panic");
}
