//! An invitation that goes out, with the keys to past messages or without them.

use std::time::Duration;

use matrix_sdk::ruma::UserId;
use serde_json::{Value, json};

use super::{
    BOB, BUDGET, ROOM, alice_in, alice_with_a_past, count, encryption, error, invite,
    is_invitation, is_media, is_members, is_membership, is_to_device, is_upload, keys_of, say,
    stored_keys_of, visibility,
};
use crate::matrix::direct::Door;
use crate::matrix::invite::failures::Asked;
use crate::matrix::invite::past::past_messages;
use crate::matrix::invite::{LOOK, PastMessages, PastShared, is_in};
use crate::matrix::spaces::fake::{self, Reply, Request};

/// A name of theirs that is none does not hide that they are there.
#[tokio::test]
async fn whether_someone_is_invited_is_told_by_their_membership_alone() {
    for (answer, expected) in [
        (json!({ "membership": "invite" }), Some(true)),
        (
            json!({ "membership": "join", "displayname": 7 }),
            Some(true),
        ),
        (json!({ "membership": "ban" }), Some(false)),
        (json!({ "membership": 7 }), None),
        (json!({}), None),
    ] {
        let (server, _client, room) = alice_in(Vec::new(), None, move |request| {
            is_membership(request).then(|| Reply::Json(answer.to_string()))
        })
        .await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        assert_eq!(is_in(&room, bob, LOOK).await, expected);
        assert_eq!(count(&server, is_membership), 1);
    }
    for (reply, expected) in [
        (error(404, "M_NOT_FOUND"), Some(false)),
        (error(404, "M_UNRECOGNIZED"), None),
        (error(403, "M_FORBIDDEN"), None),
    ] {
        let (server, _client, room) = alice_in(Vec::new(), None, move |request| {
            is_membership(request).then(|| reply.clone())
        })
        .await;
        let bob = <&UserId>::try_from(BOB).unwrap();
        assert_eq!(is_in(&room, bob, LOOK).await, expected);
        assert_eq!(count(&server, is_membership), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn past_messages_are_sent_before_the_invitation() {
    let bob = keys_of(BOB, "BOBDEVICE").await;
    let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    let at = |which: fn(&Request) -> bool| server.requests().iter().position(which).unwrap();
    assert!(at(is_upload) < at(is_to_device));
    assert!(at(is_to_device) < at(is_invitation));
    // To Bob's device, and to nobody else.
    let told = server.requests().into_iter().find(is_to_device).unwrap();
    let told: Value = serde_json::from_str(&told.body).unwrap();
    let people = told["messages"].as_object().unwrap();
    assert_eq!(people.keys().collect::<Vec<_>>(), [BOB]);
    assert!(told["messages"][BOB]["BOBDEVICE"].is_object());
}

/// The SDK says nothing when there was nobody to give the keys to.
#[tokio::test(flavor = "multi_thread")]
async fn someone_without_a_verified_device_is_invited_and_it_is_said_that_they_got_nothing() {
    let (server, client, _room) = alice_with_a_past(None, |_| None).await;
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::NoVerifiedDevice));
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 1);
}

/// The keys went out, so neither "they got nothing" nor "they have it" is true.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_went_to_a_stored_device_alone_are_not_said_to_have_arrived() {
    let bob = stored_keys_of(BOB).await;
    let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Unsure));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(count(&server, is_invitation), 1);
}

/// Turned off, nothing of the past leaves this device: no file with keys, no word to the
/// person's devices. What is written next is for them too: the members are asked for
/// again before it goes out, and its key goes to Bob.
#[tokio::test(flavor = "multi_thread")]
async fn without_past_messages_no_key_is_sent_but_the_next_message_is_for_them_too() {
    let bob = keys_of(BOB, "BOBDEVICE").await;
    let (server, client, room) = alice_with_a_past(Some(bob), |_| None).await;
    let asked = count(&server, is_members);
    let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::No));
    assert_eq!(count(&server, is_invitation), 1);
    assert_eq!(count(&server, is_media), 0);
    assert_eq!(count(&server, is_to_device), 0);
    say(&room, "after").await;
    assert_eq!(count(&server, is_members), asked + 1);
    assert_eq!(count(&server, is_to_device), 1);
}

/// The SDK shares from a verified device only, and would fail the invitation on this one.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_not_verified_still_invites() {
    let elsewhere = keys_of(fake::ME, "ELSEWHERE").await.query;
    let state = vec![encryption(), visibility("shared")];
    let (server, client, room) = alice_in(state, None, move |request| {
        (request.path.ends_with("/keys/query") && request.body.contains(fake::ME))
            .then(|| Reply::Json(elsewhere.to_string()))
    })
    .await;
    let me = <&UserId>::try_from(fake::ME).unwrap();
    crate::matrix::direct::identity_now(&client, me)
        .await
        .unwrap();
    say(&room, "before").await;
    assert_eq!(
        past_messages(&room, &Door::default()).await,
        PastMessages::Unverified
    );
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::No));
    assert_eq!(count(&server, is_invitation), 1);
    assert_eq!(count(&server, is_media), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_alone_is_given_up_on_when_the_server_is_silent() {
    let (_server, client, _room) = alice_in(vec![], None, |request| {
        is_invitation(request).then_some(Reply::Never)
    })
    .await;
    let budget = Duration::from_millis(200);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, false, None, budget)
        .await
        .unwrap_err();
    assert!(!failed.sharing);
    assert!(failed.text.contains(crate::matrix::requests::TOO_SLOW));
}
