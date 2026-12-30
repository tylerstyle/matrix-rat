//! What counts as verified once both have said that the emoji match: which of the two devices it was
//! about, that a signature has to be there, and by which identity. Also when the word that all is done
//! comes before the confirmation.

use std::time::Duration;

use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::sync::sync_events::DeviceLists;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk_base::crypto::secret_storage::SecretStorageKey;
use matrix_sdk_base::crypto::types::requests::AnyOutgoingRequest;
use matrix_sdk_base::crypto::{DecryptionSettings, EncryptionSyncChanges, TrustRequirement};
use serde_json::json;

use super::{OTHER, OURS, Pair, THE_OTHER, THIRD, THIS, makes_the_identity, me, the_other};
use crate::matrix::RecoveryStatus;
use crate::matrix::verify::{
    Answer, DeviceTrust, Identity, VerifyCmd, VerifyStage, VerifyUpdate, recovery_to_ask,
};

#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_verifies_this_one() {
    let mut pair = Pair::new(OTHER).await;
    let sas = pair.we_ask(VerifyCmd::Request).await;
    assert!(!pair.was_verified());
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// Measured real-browser race: both devices confirm within one round trip, and the new
/// device's `done` arrives at the verified old device (`OURS`) ahead of its own `mac` in
/// the same sync answer (`[done, mac]`). `on_request(Done)` immediately invokes
/// `catch_up`, which feeds `done` back to `Sas` and hurries the queued signature upload
/// (`m.dummy`) instead of waiting for a 30 s encryption sync poll.
#[tokio::test(flavor = "multi_thread")]
async fn done_before_mac_at_old_device_uploads_signature_at_once() {
    let mut pair = Pair::new(OURS).await;
    let theirs = pair.they_ask().await;
    // New device (`OTHER`) confirms first; hold its `mac` so `done` can overtake it.
    let (mac_requests, signature) = theirs.confirm().await.unwrap();
    assert!(signature.is_none());
    // Old device (`OURS`) confirms and sends its `mac` to `home.from_us`. Wait without
    // calling `sync_once` so `OURS` sees neither `done` nor `mac` until we batch them.
    pair.answers(Answer::Match).await;
    let began = std::time::Instant::now();
    loop {
        pair.take_events();
        let mac_sent = pair
            .home
            .lock()
            .unwrap()
            .from_us
            .iter()
            .any(|ev| ev["type"] == "m.key.verification.mac");
        if mac_sent && pair.stage() == Some(&VerifyStage::Confirmed) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "OURS never confirmed and sent mac: {:?}",
            pair.stages
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Deliver `OURS`'s `mac` to `OTHER` so `OTHER` queues its `done`.
    let came: Vec<_> = pair.home.lock().unwrap().from_us.drain(..).collect();
    let mut changed = DeviceLists::new();
    changed.changed.push(me().to_owned());
    let changes = EncryptionSyncChanges {
        to_device_events: came
            .iter()
            .map(|event| Raw::from_json_string(event.to_string()).unwrap())
            .collect(),
        changed_devices: &changed,
        one_time_keys_counts: &serde_json::from_value(json!({ "signed_curve25519": 50 })).unwrap(),
        unused_fallback_keys: None,
        next_batch_token: None,
    };
    let settings = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    pair.other
        .receive_sync_changes(changes, &settings)
        .await
        .unwrap();
    // Queue `OTHER`'s `done` into `home.for_us`, then append `OTHER`'s held `mac` directly
    // behind it so a single sync delivers `[done, mac]` in that exact order.
    for request in pair.other.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::ToDeviceRequest(to_device) = request.request() {
            pair.sends(to_device).await;
        }
    }
    for request in mac_requests {
        pair.sends_this(request).await;
    }
    {
        let home = pair.home.lock().unwrap();
        let types: Vec<&str> = home
            .for_us
            .iter()
            .filter_map(|ev| ev["type"].as_str())
            .collect();
        let done_pos = types
            .iter()
            .position(|t| *t == "m.key.verification.done")
            .expect("done queued for ours");
        let mac_pos = types
            .iter()
            .position(|t| *t == "m.key.verification.mac")
            .expect("mac queued for ours");
        assert!(done_pos < mac_pos, "expected [done, mac], got {types:?}");
    }
    let nudges_before = pair.dummy_nudges();
    let uploads_before = pair
        .server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/signatures/upload"))
        .count();

    // One sync delivers `[done, mac]` to `OURS`; `catch_up` finishes the comparison and
    // hurries the queued signature upload via `m.dummy`.
    pair.client
        .sync_once(SyncSettings::default())
        .await
        .unwrap();
    pair.until("done and hurry nudge sent", |pair| {
        pair.stage() == Some(&VerifyStage::Done) && pair.dummy_nudges() > nudges_before
    })
    .await;
    assert_eq!(pair.ended(), (THE_OTHER, "Done".to_owned()));
    let uploads_after = pair
        .server
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/signatures/upload"))
        .count();
    assert!(
        uploads_after > uploads_before,
        "verified device must upload its signature for the new device immediately"
    );
    let other_device = pair
        .client
        .encryption()
        .get_device(me(), OTHER.into())
        .await
        .unwrap()
        .unwrap();
    assert!(other_device.is_verified());
    pair.verifier.abandon().await;
}

/// When `done` overtakes `mac`, `Flow::catch_up` feeds `done` back to the SDK outside sync:
/// once that completes the comparison, it nudges `send_queued` (`m.dummy`) so the queued
/// signature upload (on the verified device) or secret requests (on the new one) leave right
/// away instead of waiting for the 30 s encryption sync poll. While `mac` has not arrived
/// yet, no-op `catch_up` ticks do not spam nudges.
#[tokio::test(flavor = "multi_thread")]
async fn a_done_that_overtakes_the_confirmation_hurries_what_was_queued() {
    for (owner, command, verifies) in [
        (OTHER, VerifyCmd::Request, THIS),
        (OURS, the_other(), THE_OTHER),
    ] {
        let mut pair = Pair::new(owner).await;
        let theirs = pair.we_ask(command).await;
        let ours = pair.client.encryption();
        let ours = ours
            .get_verification_request(me(), theirs.flow_id().as_str())
            .await
            .unwrap();
        let (confirmation, signature) = theirs.confirm().await.unwrap();
        assert!(signature.is_none());
        pair.answers(Answer::Match).await;
        pair.until("the word that it is done", |_| ours.is_done())
            .await;
        let nudges_before_mac = pair.dummy_nudges();
        // While `mac` is still on its way, `catch_up` ticks are no-ops and send no nudges.
        for _ in 0..20 {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(pair.stage(), Some(&VerifyStage::Confirmed), "{owner}");
        assert_eq!(
            pair.dummy_nudges(),
            nudges_before_mac,
            "{owner}: no-op catch_up ticks must not spam m.dummy"
        );
        for request in confirmation {
            pair.sends_this(request).await;
        }
        pair.until("the end", |pair| {
            pair.stage().is_some_and(VerifyStage::is_final)
        })
        .await;
        assert_eq!(pair.ended(), (verifies, "Done".to_owned()));
        pair.until("catch_up hurried queued outgoing work", |pair| {
            pair.dummy_nudges() > nudges_before_mac
        })
        .await;
        pair.verifier.abandon().await;
    }
}

/// The other one said that they match, too, and went away before it had signed this one:
/// nobody else counts this device as verified, so it does not call itself that, until the
/// signature is there.
#[tokio::test(flavor = "multi_thread")]
async fn this_device_is_not_called_verified_before_the_other_one_has_signed_it() {
    let mut pair = Pair::new(OTHER).await;
    pair.home.lock().unwrap().held = Some(Vec::new());
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unsigned".to_owned()));
    let done = |update: &VerifyUpdate| update.stage == VerifyStage::Done;
    assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
    assert!(!pair.was_verified(), "{:?}", pair.status);
    pair.until("the other device uploads its signature into held", |pair| {
        !pair.home.lock().unwrap().held.as_ref().unwrap().is_empty()
    })
    .await;
    assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
    assert!(!pair.was_verified(), "{:?}", pair.status);
    pair.home.lock().unwrap().other_is_back();
    pair.until("the signature", |pair| pair.stages.iter().any(done))
        .await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    pair.verifier.abandon().await;
}

/// The account's identity is replaced while this device waits for that signature, and the new
/// one signs it: that is not the one that was confirmed here.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_took_the_place_of_the_confirmed_one_does_not_verify_this_device() {
    for waits in [VerifyStage::Saving, VerifyStage::Unsigned] {
        let mut pair = Pair::new(OTHER).await;
        pair.home.lock().unwrap().held = Some(Vec::new());
        let sas = pair.we_ask(VerifyCmd::Request).await;
        pair.answers(Answer::Match).await;
        pair.they_confirm(&sas).await;
        pair.until("it waits", |pair| pair.stage() == Some(&waits))
            .await;
        // (This device sees both at once.)
        pair.home.lock().unwrap().down = true;
        makes_the_identity(&pair.third, &pair.home).await;
        pair.the_third_signs(OURS).await;
        pair.home.lock().unwrap().down = false;
        pair.until("the end", |pair| !pair.is_busy()).await;
        pair.take_events();
        assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()), "{waits:?}");
        assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
        let done = |update: &VerifyUpdate| update.stage == VerifyStage::Done;
        assert!(!pair.stages.iter().any(done), "{:?}", pair.stages);
        assert!(!pair.was_verified(), "{:?}", pair.status);
        let own = pair.client.encryption().get_own_device().await;
        assert!(own.unwrap().unwrap().is_cross_signed_by_owner());
        pair.verifier.abandon().await;
    }
}

/// Both say at the same moment that the emoji match: the other one gets our confirmation while
/// its own is on the way, and the word that it is done overtakes that. Nobody has to verify
/// again for it, whichever of the two is the verified one.
#[tokio::test(flavor = "multi_thread")]
async fn a_done_that_overtakes_the_confirmation_of_another_device_still_verifies() {
    for (owner, command, verifies) in [
        (OTHER, VerifyCmd::Request, THIS),
        (OURS, the_other(), THE_OTHER),
    ] {
        let mut pair = Pair::new(owner).await;
        let theirs = pair.we_ask(command).await;
        let ours = pair.client.encryption();
        let ours = ours.get_verification_request(me(), theirs.flow_id().as_str());
        let ours = ours.await.unwrap();
        let (confirmation, signature) = theirs.confirm().await.unwrap();
        assert!(signature.is_none());
        pair.answers(Answer::Match).await;
        pair.until("the word that it is done", |_| ours.is_done())
            .await;
        // As long as the confirmation is on its way nobody is verified.
        for _ in 0..30 {
            pair.round().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(pair.stage(), Some(&VerifyStage::Confirmed), "{owner}");
        assert_eq!(pair.was_verified(), owner == OURS);
        for request in confirmation {
            pair.sends_this(request).await;
        }
        pair.until("the end", |pair| {
            pair.stage().is_some_and(VerifyStage::is_final)
        })
        .await;
        assert_eq!(pair.ended(), (verifies, "Done".to_owned()));
        assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
        let encryption = pair.client.encryption();
        let other = encryption.get_device(me(), OTHER.into()).await;
        assert!(other.unwrap().unwrap().is_verified());
        pair.verifier.abandon().await;
    }
}

/// A device asked for by itself is named from the first word on, and so is which of the two
/// gets verified.
#[tokio::test(flavor = "multi_thread")]
async fn asking_one_device_says_from_the_start_whom_it_verifies() {
    for (owner, verifies) in [(OTHER, THIS), (OURS, THE_OTHER)] {
        let mut pair = Pair::new(owner).await;
        pair.we_ask(the_other()).await;
        let first = pair.stages.first().unwrap();
        assert_eq!(first.stage, VerifyStage::Waiting);
        assert_eq!((first.own, first.this_device), (true, verifies), "{owner}");
        assert_eq!(first.peer, pair.stages.last().unwrap().peer);
        assert!(pair.stages.iter().all(|update| update.one_device));
        pair.verifier.abandon().await;
    }
}

/// The same when the other one asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_verified_device_that_asks_verifies_this_one() {
    let mut pair = Pair::new(OTHER).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn this_verified_device_verifies_another() {
    let mut pair = Pair::new(OURS).await;
    let sas = pair.we_ask(the_other()).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THE_OTHER, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    pair.verifier.abandon().await;
}

/// Two new devices compare emoji: neither knows the account's identity for sure.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_verified_does_not_verify_this_one() {
    let mut pair = Pair::new(THIRD).await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The other one is signed, so it is asked, but never confirmed the identity itself.
#[tokio::test(flavor = "multi_thread")]
async fn nor_does_a_signed_device_that_has_not_confirmed_the_identity() {
    let mut pair = Pair::new(THIRD).await;
    pair.the_third_signs(OTHER).await;
    pair.round().await;
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The identity was made anew, and the other device does not know that yet.
#[tokio::test(flavor = "multi_thread")]
async fn nor_does_one_that_knows_an_earlier_identity() {
    let mut pair = Pair::new(OTHER).await;
    pair.behind = true;
    makes_the_identity(&pair.third, &pair.home).await;
    pair.round().await;
    let sas = pair.they_ask().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Unconfirmed".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// A signature by an identity that was not confirmed here says nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_signature_alone_does_not_make_this_device_verified() {
    let mut pair = Pair::new(THIRD).await;
    pair.the_third_signs(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Unverified);
    let own = pair.client.encryption().get_own_device().await;
    assert!(own.unwrap().unwrap().is_cross_signed_by_owner());
    assert!(!pair.was_verified(), "{:?}", pair.status);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    pair.verifier.abandon().await;
}

/// The other device goes away while the emoji are compared: nothing is left to trust.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_gone_at_the_end_is_not_verified() {
    let mut pair = Pair::new(OURS).await;
    let sas = pair.we_ask(the_other()).await;
    pair.home.lock().unwrap().devices.remove(OTHER);
    pair.round().await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THE_OTHER, "Unconfirmed".to_owned()));
    pair.verifier.abandon().await;
}

/// The account's identity is replaced, by another device: this one says so, and that it is
/// not verified, until it is verified again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_identity_is_said_until_this_device_is_verified_again() {
    let mut pair = Pair::new(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.was_replaced(), "{:?}", pair.status);
    makes_the_identity(&pair.other, &pair.home).await;
    pair.until("the news", |pair| {
        pair.status.last().is_some_and(|status| status.replaced)
    })
    .await;
    let status = *pair.status.last().unwrap();
    assert_eq!(status.device, DeviceTrust::Unverified);
    assert_eq!(status.identity, Identity::Present);
    let sas = pair.we_ask(VerifyCmd::Request).await;
    pair.both_confirm(&sas).await;
    assert_eq!(pair.ended(), (THIS, "Done".to_owned()));
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    assert!(!pair.status.last().unwrap().replaced);
    pair.verifier.abandon().await;
}

/// While it is replaced, the app is not told to ask for the recovery key, which this device
/// does lack: the key the user has may be the one of the identity before.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_identity_is_no_reason_to_ask_for_the_recovery_key() {
    let mut pair = Pair::new(OURS).await;
    assert_eq!(pair.in_the_end().await, DeviceTrust::Verified);
    {
        let kept = SecretStorageKey::new();
        let mut home = pair.home.lock().unwrap();
        let default = json!({ "key": kept.key_id() });
        home.data
            .insert("m.secret_storage.default_key".to_owned(), default);
        let about = serde_json::to_value(kept.event_content()).unwrap();
        home.data.insert(kept.event_type().to_string(), about);
    }
    makes_the_identity(&pair.other, &pair.home).await;
    pair.until("the news", |pair| {
        pair.status
            .last()
            .is_some_and(|status| status.replaced && status.recovery == RecoveryStatus::NeedsKey)
    })
    .await;
    assert_eq!(recovery_to_ask(&pair.client).await, RecoveryStatus::Unknown);
    // Known for sure again, and the keys still not here: now the key is what helps.
    let own = pair.client.encryption().get_user_identity(me()).await;
    own.unwrap().unwrap().verify().await.unwrap();
    pair.until_own(true).await;
    assert_eq!(
        recovery_to_ask(&pair.client).await,
        RecoveryStatus::NeedsKey
    );
    pair.verifier.abandon().await;
}
