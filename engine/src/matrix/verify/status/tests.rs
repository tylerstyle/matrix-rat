use super::{recovery_states, verification_states};

/// Whether this device is verified, and recovery's state, keep no waker for the
/// security watch's turns for other things (each change of anyone's devices), as
/// eyeball's `Subscriber` kept one each.
#[tokio::test]
async fn the_security_states_keep_no_waker_for_turns_of_the_watch_they_did_not_wake() {
    use crate::wakers::testing::kept_over_turns;

    let client = crate::matrix::left::testing::Server::default()
        .client()
        .await;
    let encryption = client.encryption();
    let mut bare = encryption.verification_state();
    assert!(
        kept_over_turns(&mut bare, 50) >= 50,
        "as the SDK hands it out"
    );
    let mut verification = verification_states(&encryption);
    assert_eq!(kept_over_turns(&mut verification, 50), 0);
    assert!(
        verification.kept() <= 1,
        "the verification state kept {} wakers",
        verification.kept()
    );
    let mut recovery = recovery_states(&encryption);
    assert_eq!(kept_over_turns(&mut recovery, 50), 0);
    assert!(
        recovery.kept() <= 1,
        "recovery's state kept {} wakers",
        recovery.kept()
    );
}
