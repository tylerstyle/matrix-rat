use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use serde_json::{Value, json};

use super::{Doubt, doubt, known, standing};
use crate::matrix::direct::Door;
use crate::matrix::invite::PastShared;
use crate::matrix::invite::failures::Asked;
use crate::matrix::invite::tests::{
    BOB, BUDGET, Bobs, ROOM, alice_who_met_bob, alice_with_a_past, count, invite,
    is_asking_for_bob, is_invitation, is_media, is_membership, is_to_device, meet_bob,
};
use crate::matrix::spaces::fake::{self, Reply};

/// Nothing of the past left this device, and nobody was invited.
fn assert_nothing_sent(server: &fake::Server) {
    assert_eq!(count(server, is_media), 0);
    assert_eq!(count(server, is_to_device), 0);
    assert_eq!(count(server, is_invitation), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_whose_identity_changed_gets_the_past_only_when_the_user_was_told_and_says_so() {
    let (server, client, room, bobs) = alice_who_met_bob(2).await;
    bobs.now_has(1);
    // Whatever the popup knew: here it knew nothing.
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
        .await
        .unwrap_err();
    assert_nothing_sent(&server);
    assert!(failed.sharing);
    assert_eq!(
        failed.text,
        "Identity changed: ask them. Most people reset it themselves. Make sure before you \
         share past messages. Not invited yet."
    );
    let told = failed.doubt.unwrap();
    assert!(matches!(told, Doubt::Changed(_)));
    assert_eq!(
        doubt(&room, &Door::default(), BOB).await,
        Some(told.clone())
    );
    // It could not be checked, or that is all that was said: not the same thing.
    let less = Some(&Doubt::Unchecked);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, less, BUDGET)
        .await
        .unwrap_err();
    assert_eq!(failed.doubt.as_ref(), Some(&told));
    assert_nothing_sent(&server);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(count(&server, is_invitation), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_past_a_changed_identity_holds_up_no_invitation() {
    let (server, client, _room, bobs) = alice_who_met_bob(2).await;
    bobs.now_has(1);
    let asked = count(&server, is_asking_for_bob);
    let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::No));
    assert_eq!(count(&server, is_asking_for_bob), asked);
    assert_eq!(count(&server, is_to_device), 0);
}

/// What the user agreed to is the identity they were told about.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changed_once_more_is_told_once_more() {
    let (server, client, room, bobs) = alice_who_met_bob(3).await;
    bobs.now_has(1);
    let told = doubt(&room, &Door::default(), BOB).await.unwrap();
    bobs.now_has(2);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET)
        .await
        .unwrap_err();
    assert_nothing_sent(&server);
    let now = failed.doubt.unwrap();
    assert!(matches!(now, Doubt::Changed(_)));
    assert_ne!(now, told);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_was_accepted_is_no_news_any_more() {
    let (_server, client, room, bobs) = alice_who_met_bob(2).await;
    bobs.now_has(1);
    assert!(doubt(&room, &Door::default(), BOB).await.is_some());
    let bob = <&UserId>::try_from(BOB).unwrap();
    let identity = client.encryption().get_user_identity(bob).await;
    identity.unwrap().unwrap().pin().await.unwrap();
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
}

/// Somebody can be invited once more, to be given the past: that they are not invited yet
/// would not be true of them.
#[tokio::test(flavor = "multi_thread")]
async fn of_somebody_invited_before_it_is_not_said_that_they_are_not() {
    for (membership, not_yet) in [("invite", false), ("join", false), ("leave", true)] {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let (_server, client, _room) = alice_with_a_past(None, move |request| {
            if is_membership(request) {
                let known = json!({ "membership": membership });
                return Some(Reply::Json(known.to_string()));
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        bobs.now_has(1);
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert!(matches!(failed.doubt, Some(Doubt::Changed(_))));
        assert_eq!(
            failed.text.contains("Not invited yet."),
            not_yet,
            "{membership}: {}",
            failed.text
        );
    }
}

/// The store can have an identity and not say whether it changed: that is no word of its
/// being the same. (Here it is the user's own, which it compares with nothing.)
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_nothing_is_said_of_was_not_checked() {
    let (_server, _client, room, _bobs) = alice_who_met_bob(1).await;
    let own = known(&room, room.own_user_id()).await.unwrap();
    assert!(own.key.is_some());
    assert_eq!(own.doubt, Some(Doubt::Unchecked));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_cannot_be_checked_in_time_is_told_as_that_and_not_as_a_change() {
    let (server, client, room, bobs) = alice_who_met_bob(2).await;
    bobs.quiet.store(usize::MAX, Ordering::SeqCst);
    let short = Duration::from_millis(300);
    let failed = tokio::time::timeout(
        Duration::from_secs(5),
        invite(&client, ROOM, BOB, Asked::Invite, true, None, short),
    )
    .await
    .expect("it waited on")
    .unwrap_err();
    assert_eq!(failed.doubt, Some(Doubt::Unchecked));
    assert_eq!(
        failed.text,
        "Identity not checked. Past messages are not shared unless you turn sharing on. Not \
         invited yet."
    );
    assert_nothing_sent(&server);
    // The user said to go on, and by now the server tells of a change: that is more than
    // they were told.
    bobs.quiet.store(0, Ordering::SeqCst);
    bobs.now_has(1);
    let told = Some(&Doubt::Unchecked);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, told, BUDGET)
        .await
        .unwrap_err();
    assert!(matches!(failed.doubt, Some(Doubt::Changed(_))));
    assert_nothing_sent(&server);
    // Known now, a server that goes quiet does not make it less.
    bobs.quiet.store(usize::MAX, Ordering::SeqCst);
    let bob = <&UserId>::try_from(BOB).unwrap();
    assert_eq!(
        standing(&room, &Door::default(), bob, short).await.doubt,
        failed.doubt
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sharing_goes_on_with_someone_who_could_not_be_checked_if_the_user_says_so() {
    let (server, client, _room, bobs) = alice_who_met_bob(1).await;
    let short = Duration::from_millis(300);
    // The worker's own question gets no answer, whichever way it goes on; the SDK's does.
    bobs.quiet.store(1, Ordering::SeqCst);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, short)
        .await
        .unwrap_err();
    assert_eq!(failed.doubt, Some(Doubt::Unchecked));
    assert_nothing_sent(&server);
    bobs.quiet.store(1, Ordering::SeqCst);
    let told = failed.doubt.as_ref();
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, told, short).await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(bobs.quiet.load(Ordering::SeqCst), 0);
    assert_eq!(count(&server, is_to_device), 1);
}

/// There is nothing to compare: no question to the server, and none to the user.
#[tokio::test(flavor = "multi_thread")]
async fn somebody_never_met_is_invited_with_the_past_as_ever() {
    let bobs = Bobs::new(1).await;
    let answering = bobs.clone();
    let (server, client, room) =
        alice_with_a_past(None, move |request| answering.answer(request)).await;
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    assert_eq!(count(&server, is_asking_for_bob), 0);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
}

/// The SDK would send them nothing, and say so only after the file went up.
#[tokio::test(flavor = "multi_thread")]
async fn someone_who_was_verified_and_is_no_longer_gets_nothing_whatever_the_user_says() {
    let bobs = Bobs::new(2).await;
    let signed = Arc::new(std::sync::Mutex::new(None::<Value>));
    let (answering, signing) = (bobs.clone(), signed.clone());
    let (server, client, room) = alice_with_a_past(None, move |request| {
        if request.path.ends_with("/keys/signatures/upload") && request.body.contains(BOB) {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let key = body[BOB].as_object().unwrap().values().next().unwrap();
            *signing.lock().unwrap() = Some(key["signatures"][fake::ME].clone());
            return Some(Reply::Json("{}".into()));
        }
        // The first identity comes with Alice's signature, once she has given it.
        if is_asking_for_bob(request) && answering.at.load(Ordering::SeqCst) == 0 {
            let mut query = answering.keys[0].query.clone();
            if let Some(signature) = &*signing.lock().unwrap() {
                query["master_keys"][BOB]["signatures"][fake::ME] = signature.clone();
            }
            return Some(Reply::Json(query.to_string()));
        }
        answering.answer(request)
    })
    .await;
    meet_bob(&client).await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let encryption = client.encryption();
    let identity = encryption.get_user_identity(bob).await.unwrap().unwrap();
    identity.verify().await.unwrap();
    let identity = crate::matrix::direct::identity_now(&client, bob)
        .await
        .unwrap();
    assert!(identity.unwrap().is_verified());
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    bobs.now_has(1);
    assert_eq!(
        doubt(&room, &Door::default(), BOB).await,
        Some(Doubt::NoLongerVerified)
    );
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
        .await
        .unwrap_err();
    assert_eq!(failed.doubt, Some(Doubt::NoLongerVerified));
    assert_eq!(
        failed.text,
        "No longer verified. Their identity or yours changed: verify them again, or withdraw \
         the verification in their User info, to share past messages. Not invited yet."
    );
    assert_nothing_sent(&server);
    // Why the popup offers no switch for them.
    let told = Some(&Doubt::NoLongerVerified);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, told, BUDGET)
        .await
        .unwrap_err();
    assert!(failed.text.contains("Verify them again"), "{}", failed.text);
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 0);
    // One of the two ways out that are named: the identity they have now is taken as it
    // is, without being verified.
    let identity = encryption.get_user_identity(bob).await.unwrap().unwrap();
    identity.withdraw_verification().await.unwrap();
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
}
