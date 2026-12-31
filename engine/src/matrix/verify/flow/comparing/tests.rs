use crate::matrix::direct::Door;
use crate::matrix::verify::flow::Target;
use crate::matrix::verify::tests::next_update;
use crate::matrix::verify::{Verifier, VerifyStage};

/// The other side's steps can come faster than they are looked at, its `done` first
/// among them. Nothing is verified by that: the emoji are compared, and only when both
/// have confirmed them is it over, whatever came first.
#[tokio::test]
async fn steps_that_come_together_verify_nobody_before_the_comparison() {
    use crate::matrix::crypto_handle::tests::{FLOW, up_to_the_emoji};
    let two = up_to_the_emoji().await;
    two.they_are_done_already().await;
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let request = request.expect("the request");
    assert!(request.is_done(), "the SDK calls the request done");

    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(Some(request), Target::User(them.to_owned()));
    let stage = next_update(&mut rx, "U").await.stage;
    assert!(matches!(stage, VerifyStage::Compare { .. }), "{stage:?}");

    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    // (There is no server here that could store it.)
    assert_eq!(next_update(&mut rx, "U").await.stage, VerifyStage::Saving);
    assert!(two.ours.trusts(&two.theirs).await);
}

/// A person is verified by the account's own identity. While this device has not
/// confirmed that, a comparison with them verifies nobody, and is not shown as if.
#[tokio::test]
async fn a_device_that_is_not_verified_verifies_nobody_else() {
    use crate::matrix::crypto_handle::tests::{FLOW, ours_unverified, up_to_the_emoji_of};
    let two = up_to_the_emoji_of(ours_unverified().await).await;
    let them = two.theirs.user;
    let encryption = two.client.encryption();
    let request = encryption.get_verification_request(them, FLOW).await;
    let request = request.expect("the request");
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let mut verifier = Verifier::start(&two.client, &two.handle, tx, Door::default());
    verifier.launch(Some(request), Target::User(them.to_owned()));
    let stage = next_update(&mut rx, "U").await.stage;
    assert!(matches!(stage, VerifyStage::Compare { .. }), "{stage:?}");
    let their_mac = two.their_done_comes_first().await;
    two.ours.gets(&their_mac).await;
    let stage = next_update(&mut rx, "U").await.stage;
    let VerifyStage::Cancelled { reason } = stage else {
        panic!("{stage:?}");
    };
    assert_eq!(
        reason,
        "You both confirmed, but this device is not verified, so @them:localhost does not \
         count as verified. Verify this device first, then them again."
    );
}
