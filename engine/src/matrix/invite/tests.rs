use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{DeviceId, RoomId};
use matrix_sdk_base::crypto::OlmMachine;
use matrix_sdk_base::crypto::store::types::DehydratedDeviceKey;
use matrix_sdk_base::crypto::types::requests::AnyOutgoingRequest;
use serde_json::{Value, json};

use super::*;
use crate::matrix::spaces::fake::{self, Reply, Request};

pub(in crate::matrix) const ROOM: &str = "!rats:localhost";
pub(in crate::matrix) const BOB: &str = "@bob:localhost";
const BUDGET: Duration = Duration::from_secs(20);

/// What a server hands out of someone's: their identity with a device it has signed
/// (`/keys/query`), and a key to start talking to that device (`/keys/claim`).
pub(in crate::matrix) struct Keys {
    query: Value,
    claim: Value,
}

pub(in crate::matrix) async fn keys_of(user: &str, device: &str) -> Keys {
    let user_id = <&UserId>::try_from(user).unwrap();
    let machine = OlmMachine::new(user_id, <&DeviceId>::from(device)).await;
    identity_made_by(&machine).await
}

/// The identity that this device makes for its owner: a new one each time.
async fn identity_made_by(machine: &OlmMachine) -> Keys {
    let (user, device) = (machine.user_id().as_str(), machine.device_id().as_str());
    let made = machine.bootstrap_cross_signing(true).await.unwrap();
    let upload = made.upload_keys_req.as_ref().unwrap();
    let AnyOutgoingRequest::KeysUpload(keys) = upload.request() else {
        panic!("no upload of the device's keys");
    };
    let mut device_keys = serde_json::to_value(keys.device_keys.as_ref().unwrap()).unwrap();
    // The identity's signature of the device goes up by itself; a server adds it.
    let signed = serde_json::to_value(&made.upload_signatures_req.signed_keys).unwrap();
    let signatures = signed[user][device]["signatures"][user]
        .as_object()
        .unwrap();
    for (key, signature) in signatures {
        device_keys["signatures"][user][key] = signature.clone();
    }
    let one_time = serde_json::to_value(&keys.one_time_keys).unwrap();
    let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
    let identity = &made.upload_signing_keys_req;
    let mut query = json!({
        "device_keys": { user: { device: device_keys } },
        "master_keys": { user: identity.master_key },
        "self_signing_keys": { user: identity.self_signing_key },
    });
    // Shown to its owner only, whose identity is incomplete without it.
    if user == fake::ME {
        query["user_signing_keys"] = json!({ user: identity.user_signing_key });
    }
    Keys {
        query,
        claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
    }
}

/// The same for someone who is logged in nowhere: what the server has is a stored
/// device (MSC3814) of theirs.
async fn stored_keys_of(user: &str) -> Keys {
    let user_id = <&UserId>::try_from(user).unwrap();
    let machine = OlmMachine::new(user_id, <&DeviceId>::from("GONE")).await;
    let made = machine.bootstrap_cross_signing(false).await.unwrap();
    let stored = machine.dehydrated_devices().create().await.unwrap();
    let key = DehydratedDeviceKey::new();
    let upload = stored
        .keys_for_upload("Stored".to_owned(), &key)
        .await
        .unwrap();
    let device = upload.device_id.as_str();
    let one_time = serde_json::to_value(&upload.one_time_keys).unwrap();
    let (key_id, key) = one_time.as_object().unwrap().iter().next().unwrap();
    let identity = &made.upload_signing_keys_req;
    Keys {
        query: json!({
            "device_keys": { user: { device: upload.device_keys } },
            "master_keys": { user: identity.master_key },
            "self_signing_keys": { user: identity.self_signing_key },
        }),
        claim: json!({ "one_time_keys": { user: { device: { key_id: key } } } }),
    }
}

pub(in crate::matrix) fn encryption() -> Value {
    fake::state(
        "m.room.encryption",
        "",
        json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
    )
}

fn visibility(shown: &str) -> Value {
    fake::state(
        "m.room.history_visibility",
        "",
        json!({ "history_visibility": shown }),
    )
}

/// [`super::invite`] while no write fence goes up.
pub(in crate::matrix) async fn invite(
    client: &Client,
    room_id: &str,
    user_id: &str,
    asked: Asked,
    share: bool,
    despite: Option<&Doubt>,
    budget: Duration,
) -> Result<PastShared, InviteFailed> {
    let door = Door::default();
    super::invite(
        client, &door, room_id, user_id, asked, share, despite, budget,
    )
    .await
}

fn is_invitation(request: &Request) -> bool {
    request.method == "POST" && request.path.ends_with(&format!("/rooms/{ROOM}/invite"))
}

/// The question whether Bob is in the room, or invited.
fn is_membership(request: &Request) -> bool {
    request
        .path
        .ends_with(&format!("/rooms/{ROOM}/state/m.room.member/{BOB}"))
}

fn is_upload(request: &Request) -> bool {
    request.method == "POST" && request.path.ends_with("/upload") && is_media(request)
}

fn is_media(request: &Request) -> bool {
    request.path.contains("/media/")
}

pub(in crate::matrix) fn is_to_device(request: &Request) -> bool {
    request.path.contains("/sendToDevice/")
}

/// The answer to `/members` of [`ROOM`]: these people, with their membership.
pub(in crate::matrix) fn member_list(people: &[(&str, &str)]) -> Value {
    let events: Vec<Value> = people
        .iter()
        .map(|(user, membership)| {
            let content = json!({ "membership": membership });
            let mut event = fake::state("m.room.member", user, content);
            event["room_id"] = json!(ROOM);
            event
        })
        .collect();
    json!({ "chunk": events })
}

pub(in crate::matrix) fn is_members(request: &Request) -> bool {
    request.path.ends_with("/members")
}

pub(in crate::matrix) fn count(server: &fake::Server, which: impl Fn(&Request) -> bool) -> usize {
    server.requests().iter().filter(|r| which(r)).count()
}

fn error(status: u16, errcode: &str) -> Reply {
    let body = json!({ "errcode": errcode, "error": "words of the server" });
    Reply::Status(status, body.to_string())
}

/// Alice, signed in to a server where she is in [`ROOM`] with `state`, and where Bob
/// has `bob`'s keys. `first` has the first say on every request.
pub(in crate::matrix) async fn alice_in(
    state: Vec<Value>,
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Client, Room) {
    let server = server_of_alice(state, bob, first).await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    (server, client, room)
}

async fn server_of_alice(
    state: Vec<Value>,
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> fake::Server {
    let invited = Arc::new(AtomicBool::new(false));
    fake::Server::answering(
        json!({ "join": { ROOM: fake::joined(false, state) } }),
        Box::new(move |request| {
            if let Some(reply) = first(request) {
                return Some(reply);
            }
            let path = request.path.as_str();
            let answer = if is_invitation(request) {
                invited.store(true, Ordering::SeqCst);
                json!({})
            } else if is_members(request) {
                let mut members = vec![(fake::ME, "join")];
                if invited.load(Ordering::SeqCst) {
                    members.push((BOB, "invite"));
                }
                member_list(&members)
            } else if is_membership(request) {
                if !invited.load(Ordering::SeqCst) {
                    return Some(error(404, "M_NOT_FOUND"));
                }
                json!({ "membership": "invite" })
            } else if path.ends_with("/keys/query") && request.body.contains(BOB) {
                match &bob {
                    Some(bob) => bob.query.clone(),
                    None => json!({ "device_keys": {} }),
                }
            } else if path.ends_with("/keys/claim") {
                match &bob {
                    Some(bob) => bob.claim.clone(),
                    None => json!({ "one_time_keys": {} }),
                }
            } else if is_upload(request) {
                json!({ "content_uri": "mxc://localhost/keys" })
            } else if path.ends_with("/media/config") {
                json!({ "m.upload.size": 1_000_000 })
            } else if request.method == "PUT" && path.contains("/send/") {
                json!({ "event_id": "$sent" })
            } else if request.method == "GET"
                && (path.contains("/account_data/")
                    || path.ends_with("/room_keys/version")
                    || path.contains("/state/m.room.encryption"))
            {
                return Some(error(404, "M_NOT_FOUND"));
            } else {
                return None;
            };
            Some(Reply::Json(answer.to_string()))
        }),
    )
    .await
}

/// Alice as [`alice_in`], her device verified, in an encrypted room with an open history
/// that has a message in it.
async fn alice_with_a_past(
    bob: Option<Keys>,
    first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> (fake::Server, Client, Room) {
    let state = vec![encryption(), visibility("shared")];
    let (server, client, room) = alice_in(state, bob, first).await;
    have_a_past(&client, &room).await;
    assert_eq!(count(&server, is_to_device), 0);
    (server, client, room)
}

async fn have_a_past(client: &Client, room: &Room) {
    let encryption = client.encryption();
    encryption.bootstrap_cross_signing(None).await.unwrap();
    say(room, "before").await;
    assert_eq!(
        past_messages(room, &Door::default()).await,
        PastMessages::Shareable
    );
}

pub(in crate::matrix) async fn say(room: &Room, text: &str) {
    room.send(RoomMessageEventContent::text_plain(text))
        .await
        .unwrap();
}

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
async fn what_the_invited_can_read_is_known_for_each_kind_of_room() {
    for (state, expected) in [
        (vec![], PastMessages::Open),
        (vec![visibility("shared")], PastMessages::Open),
        (vec![visibility("joined")], PastMessages::FromJoin),
        (
            vec![encryption(), visibility("joined")],
            PastMessages::FromJoin,
        ),
        (
            vec![encryption(), visibility("invited")],
            PastMessages::FromInvite,
        ),
        // Nothing said is an open history; without cross-signing nothing can be shared.
        (vec![encryption()], PastMessages::NoCrossSigning),
        (
            vec![encryption(), visibility("world_readable")],
            PastMessages::NoCrossSigning,
        ),
    ] {
        let shown = format!("{state:?}");
        let (_server, _client, room) = alice_in(state, None, |_| None).await;
        assert_eq!(
            past_messages(&room, &Door::default()).await,
            expected,
            "{shown}"
        );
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
async fn when_past_messages_cannot_be_shared_nobody_is_invited_and_that_is_what_is_said() {
    for (status, errcode, start) in [
        (
            413,
            "M_TOO_LARGE",
            "Not invited. Past messages could not be shared: ",
        ),
        // Said of the file or of the invitation: no more is claimed than is known. (Bob
        // was never met, so there is no device yet that could have the keys.)
        (400, "M_UNKNOWN", "Not invited: words of the server"),
    ] {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let (server, client, _room) = alice_with_a_past(Some(bob), move |request| {
            is_upload(request).then(|| error(status, errcode))
        })
        .await;
        let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
            .await
            .unwrap_err();
        assert!(failed.sharing, "{errcode}");
        assert!(failed.text.starts_with(start), "{}", failed.text);
        assert!(
            failed.text.ends_with(". Try again, or turn sharing off."),
            "{}",
            failed.text
        );
        assert_eq!(count(&server, is_invitation), 0);
        // And without the past it goes through.
        let result = invite(&client, ROOM, BOB, Asked::Invite, false, None, BUDGET).await;
        assert_eq!(result, Ok(PastShared::No));
        assert_eq!(count(&server, is_invitation), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_that_is_refused_is_not_blamed_on_past_messages() {
    let refused = "Could not invite: not allowed (words of the server)";
    // Refused after the keys were sent, which is said; not where none were.
    let with_keys = format!("{refused}. {KEYS_OUT}");
    for (share, device, text) in [
        (true, true, with_keys.as_str()),
        (true, false, refused),
        (false, true, refused),
    ] {
        let bob = if device {
            Some(keys_of(BOB, "BOBDEVICE").await)
        } else {
            None
        };
        let (server, client, _room) = alice_with_a_past(bob, |request| {
            is_invitation(request).then(|| error(403, "M_FORBIDDEN"))
        })
        .await;
        let failed = invite(&client, ROOM, BOB, Asked::Invite, share, None, BUDGET)
            .await
            .unwrap_err();
        assert_eq!(failed.text, text);
        assert!(!failed.sharing);
        assert_eq!(count(&server, is_to_device) > 0, share && device);
        // The server has said it: it is asked no more than before the keys were sent.
        assert_eq!(count(&server, is_membership), usize::from(share));
    }
}

/// The server can take an invitation and its answer get lost. Nobody is told then that
/// someone was not invited who was, whichever way it was asked for.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_whose_answer_is_lost_is_told_as_the_server_has_it() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Lost {
        Cut,
        /// A server in front of it answers. (501, which the SDK does not try again on its
        /// own, as it does others for minutes.)
        Broken,
        /// Not in time. (With past messages it is the SDK that waits, for longer.)
        Silence,
    }
    use Lost::{Broken, Cut, Silence};
    let ways = [
        (Asked::Invite, true, Cut),
        (Asked::Invite, true, Broken),
        (Asked::Invite, false, Cut),
        (Asked::Invite, false, Broken),
        (Asked::Invite, false, Silence),
        (Asked::Accept, true, Cut),
        (Asked::Accept, false, Cut),
    ];
    let mut rows = tokio::task::JoinSet::new();
    for (asked, share, lost) in ways {
        for has in [Some("invite"), Some("join"), Some("leave"), None] {
            rows.spawn(async move {
                let bob = keys_of(BOB, "BOBDEVICE").await;
                let out = AtomicBool::new(false);
                let (server, client, room) = alice_with_a_past(Some(bob), move |request| {
                    if is_invitation(request) {
                        out.store(true, Ordering::SeqCst);
                        return Some(match lost {
                            Cut => Reply::Cut,
                            Broken => error(501, "M_UNKNOWN"),
                            Silence => Reply::Never,
                        });
                    }
                    if !is_membership(request) {
                        return None;
                    }
                    Some(match has {
                        _ if !out.load(Ordering::SeqCst) => error(404, "M_NOT_FOUND"),
                        Some(known) => Reply::Json(json!({ "membership": known }).to_string()),
                        None => error(403, "M_FORBIDDEN"),
                    })
                })
                .await;
                let budget = match lost {
                    Silence => Duration::from_secs(2),
                    Cut | Broken => BUDGET,
                };
                let result = invite(&client, ROOM, BOB, asked, share, None, budget).await;
                let shown = format!("{asked:?}, {share}, {lost:?}, {has:?}");
                assert_eq!(count(&server, is_to_device), usize::from(share), "{shown}");
                let members = count(&server, is_members);
                say(&room, "after").await;
                // They may be in: the next message is not sent without asking who is.
                assert_eq!(count(&server, is_members), members + 1, "{shown}");
                let why = match lost {
                    Cut => "the server could not be reached",
                    Broken => "words of the server",
                    Silence => "the server did not answer in time",
                };
                let expected = match (asked, has) {
                    (_, Some("invite" | "join")) => {
                        let past = if share {
                            PastShared::Given
                        } else {
                            PastShared::No
                        };
                        assert_eq!(result, Ok(past), "{shown}");
                        return;
                    }
                    (Asked::Invite, Some(_)) if share && lost == Broken => {
                        format!("Not invited: {why}. {KEYS_OUT_AGAIN}")
                    }
                    (_, Some(_)) => {
                        let text = format!("Could not {}: {why}", asked.what());
                        if share {
                            format!("{text}. {KEYS_OUT}")
                        } else {
                            text
                        }
                    }
                    (_, None) => {
                        let done = match asked {
                            Asked::Invite => "the invitation went out",
                            Asked::Accept => "@bob:localhost was let in",
                        };
                        let text = format!("It is not known whether {done} ({why}).");
                        if share {
                            format!("{text} {KEYS_OUT}")
                        } else {
                            text
                        }
                    }
                };
                let failed = result.expect_err(&shown);
                assert_eq!(failed.text, expected, "{shown}");
                assert_eq!(failed.to_be_read, share || has.is_none(), "{shown}");
                assert_eq!(failed.look, has.is_none(), "{shown}");
            });
        }
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// Which step failed is not always known. What is said of the keys is true either way,
/// and turning sharing off is not named as if it took them back.
#[tokio::test(flavor = "multi_thread")]
async fn keys_that_may_be_out_are_told_of_whichever_step_failed() {
    let again = "Try again, or turn sharing off.";
    let out = KEYS_OUT_AGAIN;
    let mut rows = tokio::task::JoinSet::new();
    for (step, cut, device, text) in [
        (
            is_upload as fn(&Request) -> bool,
            true,
            true,
            format!(
                "Not invited. Past messages could not be shared: the server could not be \
                 reached. {again}"
            ),
        ),
        (
            is_to_device,
            true,
            true,
            format!("Not invited: the server could not be reached. {out}"),
        ),
        (
            is_to_device,
            false,
            true,
            format!("Not invited: words of the server. {out}"),
        ),
        (
            is_invitation,
            false,
            true,
            format!("Not invited: words of the server. {out}"),
        ),
        // There was nobody to send them to.
        (
            is_invitation,
            false,
            false,
            format!("Not invited: words of the server. {again}"),
        ),
    ] {
        rows.spawn(async move {
            let bob = keys_of(BOB, "BOBDEVICE").await;
            let bob = device.then_some(bob);
            let (_server, client, _room) = alice_with_a_past(bob, move |request| {
                step(request).then(|| {
                    if cut {
                        Reply::Cut
                    } else {
                        error(501, "M_UNKNOWN")
                    }
                })
            })
            .await;
            let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
                .await
                .unwrap_err();
            assert_eq!(failed.text, text);
            assert!(failed.sharing, "{text}");
            assert_eq!(failed.to_be_read, text.contains("the keys"), "{text}");
        });
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// That somebody is invited says something of this invitation only if they were not
/// before it; and of the past, only if it was the invitation that failed.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_invitation_is_not_taken_for_word_of_the_past() {
    let unsure = "It is not known whether past messages were shared: words of the server. \
                  Try again.";
    let before = Reply::Json(json!({ "membership": "invite" }).to_string());
    for (membership, step, reply, expected) in [
        // His devices were not even asked for yet.
        (
            before.clone(),
            is_upload as fn(&Request) -> bool,
            error(501, "M_UNKNOWN"),
            Err("Past messages could not be shared: words of the server. Try again."),
        ),
        (
            before.clone(),
            is_to_device,
            error(501, "M_UNKNOWN"),
            Err(unsure),
        ),
        // What was before is not known.
        (
            error(403, "M_FORBIDDEN"),
            is_invitation,
            error(501, "M_UNKNOWN"),
            Err(unsure),
        ),
        (
            before.clone(),
            is_upload,
            Reply::Cut,
            Err(
                "Past messages could not be shared: the server could not be reached. Try \
                 again.",
            ),
        ),
        (before, is_invitation, Reply::Cut, Ok(PastShared::Given)),
    ] {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let failed = AtomicBool::new(false);
        let (_server, client, _room) = alice_with_a_past(Some(bob), move |request| {
            if step(request) {
                failed.store(true, Ordering::SeqCst);
                return Some(reply.clone());
            }
            is_membership(request).then(|| {
                if failed.load(Ordering::SeqCst) {
                    Reply::Json(json!({ "membership": "invite" }).to_string())
                } else {
                    membership.clone()
                }
            })
        })
        .await;
        let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
        assert_eq!(
            result.map_err(|failed| failed.text),
            expected.map_err(str::to_owned)
        );
    }
}

/// What became of the keys is told of somebody invited before as of anyone else: that
/// there was no device to send them to, and that the identity changed while they were sent.
#[test]
fn what_became_of_the_keys_is_told_of_someone_invited_before_too() {
    let err = matrix_sdk::Error::NoOlmMachine;
    let why = explain(&err);
    let why = without_stop(&why);
    let could_not = format!("Past messages could not be shared: {why}. Try again.");
    let unsure = format!("It is not known whether past messages were shared: {why}.");
    let user = <&UserId>::try_from(BOB).unwrap();
    for (shared, text, to_be_read) in [
        (
            Some(PastShared::Changed),
            format!(
                "{unsure} Their devices may already have the keys to past messages, and their \
                 identity changed while these were sent: ask them whether they reset it."
            ),
            true,
        ),
        (None, could_not.clone(), false),
        (Some(PastShared::NoVerifiedDevice), could_not, false),
        (
            Some(PastShared::Given),
            format!("{unsure} Try again."),
            true,
        ),
        (
            Some(PastShared::Unsure),
            format!("{unsure} Try again."),
            true,
        ),
    ] {
        for asked in [Asked::Invite, Asked::Accept] {
            let failed = not_shared(asked, user, &err, Invitation::Earlier, shared);
            assert_eq!(failed.text, text, "{asked:?}, {shared:?}");
            assert_eq!(failed.to_be_read, to_be_read, "{asked:?}, {shared:?}");
            assert!(failed.sharing, "{asked:?}, {shared:?}");
        }
    }
}

/// Whoever pressed "accept" is not told of an invitation they know nothing of.
#[tokio::test(flavor = "multi_thread")]
async fn of_a_join_request_it_is_said_who_was_not_let_in() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let failing = Arc::new(AtomicBool::new(true));
    let fails = failing.clone();
    let (_server, client, _room) = alice_with_a_past(None, move |request| {
        if fails.load(Ordering::SeqCst) && is_upload(request) {
            return Some(error(413, "M_TOO_LARGE"));
        }
        answering.answer(request)
    })
    .await;
    meet_bob(&client).await;
    let accept = || invite(&client, ROOM, BOB, Asked::Accept, true, None, BUDGET);
    assert_eq!(
        accept().await.unwrap_err().text,
        "@bob:localhost was not let in. Past messages could not be shared: words of the \
         server. Try again, or turn sharing off."
    );
    failing.store(false, Ordering::SeqCst);
    bobs.now_has(1);
    let stopped = accept().await.unwrap_err();
    assert!(
        stopped.text.ends_with(" @bob:localhost is not let in yet."),
        "{}",
        stopped.text
    );
    assert!(!stopped.text.contains("invited"), "{}", stopped.text);
    let user = <&UserId>::try_from(BOB).unwrap();
    let doubt = stopped.doubt.unwrap();
    assert_eq!(
        InviteFailed::doubtful(doubt, Invitation::Unknown, Asked::Accept, user).text,
        "Identity changed: ask them. It is not known whether @bob:localhost was let in with \
         the past messages."
    );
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

/// Bob's side of a server that hands out one identity of his after the other: `at` says
/// which of `keys`. `quiet`: how many more questions about him it does not answer.
pub(in crate::matrix) struct Bobs {
    keys: Vec<Keys>,
    at: AtomicUsize,
    quiet: AtomicUsize,
    /// He gets the next one as soon as the file with the keys is uploaded, which is
    /// after he was looked at.
    next_on_upload: AtomicBool,
}

impl Bobs {
    pub(in crate::matrix) async fn new(count: usize) -> Arc<Self> {
        let mut keys = Vec::new();
        for n in 0..count {
            keys.push(keys_of(BOB, &format!("BOBDEVICE{n}")).await);
        }
        Self::with(keys)
    }

    /// He resets his identity on the one device he has, which stays the same.
    async fn on_one_device(count: usize) -> Arc<Self> {
        let bob = <&UserId>::try_from(BOB).unwrap();
        let machine = OlmMachine::new(bob, <&DeviceId>::from("BOBDEVICE")).await;
        let mut keys = Vec::new();
        for _ in 0..count {
            keys.push(identity_made_by(&machine).await);
        }
        Self::with(keys)
    }

    fn with(keys: Vec<Keys>) -> Arc<Self> {
        Arc::new(Self {
            keys,
            at: AtomicUsize::new(0),
            quiet: AtomicUsize::new(0),
            next_on_upload: AtomicBool::new(false),
        })
    }

    pub(in crate::matrix) fn now_has(&self, n: usize) {
        self.at.store(n, Ordering::SeqCst);
    }

    pub(in crate::matrix) fn answer(&self, request: &Request) -> Option<Reply> {
        if is_upload(request) && self.next_on_upload.swap(false, Ordering::SeqCst) {
            self.at.fetch_add(1, Ordering::SeqCst);
        }
        let keys = &self.keys[self.at.load(Ordering::SeqCst)];
        if is_asking_for_bob(request) {
            let one_less = |quiet: usize| quiet.checked_sub(1);
            let quiet = self
                .quiet
                .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less);
            return Some(if quiet.is_ok() {
                Reply::Never
            } else {
                Reply::Json(keys.query.to_string())
            });
        }
        request
            .path
            .ends_with("/keys/claim")
            .then(|| Reply::Json(keys.claim.to_string()))
    }
}

/// Waits for something the server sees, for a few seconds at most.
async fn until(seen: impl Fn() -> bool) {
    for _ in 0..1000 {
        if seen() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the server did not see it");
}

fn is_asking_for_bob(request: &Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(BOB)
}

pub(in crate::matrix) async fn meet_bob(client: &Client) {
    let bob = <&UserId>::try_from(BOB).unwrap();
    let met = crate::matrix::direct::identity_now(client, bob).await;
    assert!(met.unwrap().is_some());
}

/// Alice in a room with a past she can share, and Bob, whom she has met with the first
/// of his `count` identities.
async fn alice_who_met_bob(count: usize) -> (fake::Server, Client, Room, Arc<Bobs>) {
    let bobs = Bobs::new(count).await;
    let answering = bobs.clone();
    let (server, client, room) =
        alice_with_a_past(None, move |request| answering.answer(request)).await;
    meet_bob(&client).await;
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
    (server, client, room, bobs)
}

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

/// Something else, as a sync does, hears of another identity while the invitation itself
/// is out: it is not said that nobody was invited when they were.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_when_the_past_is_out_is_told_with_the_invitation() {
    for arrived in [true, false] {
        let bobs = Bobs::new(2).await;
        let answering = bobs.clone();
        let out = AtomicBool::new(false);
        let (server, client, _room) = alice_with_a_past(None, move |request| {
            if is_invitation(request) {
                out.store(true, Ordering::SeqCst);
                return Some(Reply::Late("{}".into()));
            }
            if is_membership(request) {
                return Some(if arrived && out.load(Ordering::SeqCst) {
                    Reply::Json(json!({ "membership": "invite" }).to_string())
                } else {
                    error(404, "M_NOT_FOUND")
                });
            }
            answering.answer(request)
        })
        .await;
        meet_bob(&client).await;
        let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
        let syncing = async {
            until(|| count(&server, is_invitation) > 0).await;
            bobs.now_has(1);
            meet_bob(&client).await;
        };
        let (result, ()) = tokio::join!(sharing, syncing);
        if arrived {
            assert_eq!(result, Ok(PastShared::Changed));
        } else {
            assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
        }
        // They were on their way to the identity that was looked at.
        let told = server.requests().into_iter().find(is_to_device).unwrap();
        assert!(told.body.contains("BOBDEVICE0"));
        assert_eq!(count(&server, is_to_device), 1);
    }
}

/// Which of the two asked, the SDK or a sync beside it, cannot be told from the news: so
/// the server is asked each time before it is said that nobody was invited. One that
/// gives no answer leaves it open.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_heard_of_the_change_the_server_says_whether_the_invitation_went_out() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Says {
        Nobody,
        Has(&'static str),
        /// It does not say.
        Nothing,
        /// An answer without what was asked for.
        Blank,
        /// Not in time.
        Silence,
    }
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Told {
        Invited,
        NotInvited,
        /// Invited some time ago: that says nothing of this invitation.
        Earlier,
        Unknown,
    }
    use Says::{Blank, Has, Nobody, Nothing, Silence};
    // Each with a server and an account of its own, so all at once.
    let mut rows = tokio::task::JoinSet::new();
    for (before, after, expected) in [
        (Nobody, Nobody, Told::NotInvited),
        (Nobody, Has("invite"), Told::Invited),
        (Nobody, Has("join"), Told::Invited),
        (Nobody, Has("leave"), Told::NotInvited),
        (Has("leave"), Has("invite"), Told::Invited),
        (Has("invite"), Has("invite"), Told::Earlier),
        (Has("join"), Nothing, Told::Earlier),
        (Nobody, Nothing, Told::Unknown),
        (Nobody, Blank, Told::Unknown),
        (Nobody, Silence, Told::Unknown),
        (Nothing, Nothing, Told::Unknown),
        (Nothing, Has("invite"), Told::Unknown),
        (Nothing, Nobody, Told::NotInvited),
    ] {
        rows.spawn(async move {
            let bobs = Bobs::new(2).await;
            let answering = bobs.clone();
            let uploaded = AtomicBool::new(false);
            let (server, client, _room) = alice_with_a_past(None, move |request| {
                if is_upload(request) {
                    uploaded.store(true, Ordering::SeqCst);
                }
                if is_membership(request) {
                    let now = uploaded.load(Ordering::SeqCst);
                    return Some(match if now { after } else { before } {
                        Has(known) => Reply::Json(json!({ "membership": known }).to_string()),
                        Nobody => error(404, "M_NOT_FOUND"),
                        Nothing => error(403, "M_FORBIDDEN"),
                        Blank => Reply::Json("{}".to_owned()),
                        Silence => Reply::Never,
                    });
                }
                answering.answer(request)
            })
            .await;
            meet_bob(&client).await;
            bobs.next_on_upload.store(true, Ordering::SeqCst);
            let budget = match after {
                Silence => Duration::from_secs(5),
                Nobody | Has(_) | Nothing | Blank => BUDGET,
            };
            let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, budget).await;
            let shown = format!("{before:?}, {after:?}: {result:?}");
            assert_eq!(
                result == Ok(PastShared::Changed),
                expected == Told::Invited,
                "{shown}"
            );
            if let Err(failed) = result {
                let text = failed.text;
                assert!(matches!(failed.doubt, Some(Doubt::Changed(_))), "{shown}");
                assert!(text.starts_with("Identity changed"), "{shown}: {text}");
                assert_eq!(
                    text.ends_with("Not invited yet."),
                    expected == Told::NotInvited,
                    "{shown}: {text}"
                );
                assert_eq!(
                    text.ends_with(
                        "It is not known whether the invitation went out with the past messages."
                    ),
                    expected == Told::Unknown,
                    "{shown}: {text}"
                );
            }
            let asked = |which: fn(&Request) -> bool| {
                let requests = server.requests();
                let at = requests.iter().position(is_upload).unwrap();
                requests[at..].iter().filter(|r| which(r)).count()
            };
            assert_eq!(
                asked(is_membership),
                usize::from(expected != Told::Earlier),
                "{shown}"
            );
            assert_eq!(asked(is_to_device), 0, "{shown}");
        });
    }
    while let Some(row) = rows.join_next().await {
        row.unwrap();
    }
}

/// Between the news and the message to the device the SDK waits for the server. On a busy
/// machine that answer can be there by the time it is looked for, and then nothing waits.
#[tokio::test(flavor = "multi_thread")]
async fn news_of_another_identity_stops_the_next_step_also_when_nothing_has_to_be_waited_for() {
    let (_server, client, room, bobs) = alice_who_met_bob(2).await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let before = known(&room, bob).await.unwrap().key;
    let updates = client.encryption().user_identities_stream().await.unwrap();
    bobs.now_has(1);
    let free = tokio::sync::Mutex::new(());
    let sent = AtomicBool::new(false);
    let sharing = async {
        meet_bob(&client).await;
        drop(free.lock().await);
        sent.store(true, Ordering::SeqCst);
        Ok(())
    };
    let ended = watched(sharing, updates, bob, before.as_ref()).await;
    assert!(matches!(ended, Watched::Stopped(Doubt::Changed(_))));
    assert!(!sent.load(Ordering::SeqCst));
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

/// The same while the file goes up: nothing went to anyone.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_during_the_upload_stops_it_there() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let (server, client, _room) = alice_with_a_past(None, move |request| {
        if is_membership(request) {
            return Some(error(404, "M_NOT_FOUND"));
        }
        is_upload(request)
            .then_some(Reply::Never)
            .or_else(|| answering.answer(request))
    })
    .await;
    meet_bob(&client).await;
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let syncing = async {
        until(|| count(&server, is_upload) > 0).await;
        bobs.now_has(1);
        meet_bob(&client).await;
    };
    let both = async { tokio::join!(sharing, syncing) };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("it waited for the upload");
    assert!(matches!(result.unwrap_err().doubt, Some(Doubt::Changed(_))));
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn news_of_others_or_of_the_same_identity_stop_no_invitation() {
    const CAROL: &str = "@carol:localhost";
    let bobs = Bobs::new(1).await;
    let answering = bobs.clone();
    let carols = [
        keys_of(CAROL, "FIRST").await.query,
        keys_of(CAROL, "SECOND").await.query,
    ];
    let asked = AtomicUsize::new(0);
    let (server, client, room) = alice_with_a_past(None, move |request| {
        if request.path.ends_with("/keys/query") && request.body.contains(CAROL) {
            let n = asked.fetch_add(1, Ordering::SeqCst);
            return Some(Reply::Json(carols[n.min(1)].to_string()));
        }
        if is_upload(request) {
            let file = json!({ "content_uri": "mxc://localhost/keys" });
            return Some(Reply::Late(file.to_string()));
        }
        answering.answer(request)
    })
    .await;
    meet_bob(&client).await;
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let syncing = async {
        until(|| count(&server, is_upload) > 0).await;
        let carol = <&UserId>::try_from(CAROL).unwrap();
        for _ in 0..2 {
            let met = crate::matrix::direct::identity_now(&client, carol).await;
            assert!(met.unwrap().is_some());
        }
        let changed = super::super::identity::changed_unaccepted(&client, carol).await;
        assert_eq!(changed, Some(true));
        // Stored anew, which the SDK tells as a change.
        let bob = <&UserId>::try_from(BOB).unwrap();
        let identity = client.encryption().get_user_identity(bob).await;
        identity.unwrap().unwrap().pin().await.unwrap();
    };
    let (result, ()) = tokio::join!(sharing, syncing);
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(doubt(&room, &Door::default(), BOB).await, None);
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

/// The second net, for a change that nobody told of in time.
#[tokio::test(flavor = "multi_thread")]
async fn after_the_invitation_the_identity_is_compared_once_more() {
    let (_server, _client, room, bobs) = alice_who_met_bob(2).await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    let key = known(&room, bob).await.unwrap().key;
    assert_eq!(
        given(&room, bob, key.as_ref(), false).await,
        PastShared::Given
    );
    assert_eq!(
        given(&room, bob, key.as_ref(), true).await,
        PastShared::Changed
    );
    bobs.now_has(1);
    assert!(doubt(&room, &Door::default(), BOB).await.is_some());
    let changed = given(&room, bob, key.as_ref(), false).await;
    assert_eq!(changed, PastShared::Changed);
    assert_eq!(keys_out(changed), Some(KEYS_OUT_CHANGED));
    // Never met before: nothing to compare.
    assert_eq!(given(&room, bob, None, false).await, PastShared::Given);
}

/// The SDK asks for the person's keys once more after the file with the keys to the past
/// went up: what the server says then is what the user has to hear of, and nothing goes
/// to that identity's devices before.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_while_the_past_is_on_its_way_stops_it() {
    let (server, client, _room, bobs) = alice_who_met_bob(2).await;
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    let failed = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET)
        .await
        .unwrap_err();
    assert_eq!(count(&server, is_upload), 1);
    assert_eq!(count(&server, is_to_device), 0);
    assert_eq!(count(&server, is_invitation), 0);
    assert!(failed.sharing);
    let told = failed.doubt.unwrap();
    assert!(matches!(told, Doubt::Changed(_)));
    // Dropped half-way, it left nothing behind that stands in the way of the next one.
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, Some(&told), BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 1);
    assert_eq!(count(&server, is_invitation), 1);
}

/// The identity that was looked at is back in the store by the time the invitation is
/// through, and nothing there tells of the other one.
#[tokio::test(flavor = "multi_thread")]
async fn an_identity_that_changes_and_changes_back_is_not_passed_over() {
    let bobs = Bobs::new(2).await;
    let answering = bobs.clone();
    let (server, client, _room) = alice_with_a_past(None, move |request| {
        let reply = answering.answer(request);
        // Told of the second one once, after the upload.
        if is_asking_for_bob(request) {
            answering.now_has(0);
        }
        if is_invitation(request) {
            return Some(Reply::Late("{}".into()));
        }
        reply
    })
    .await;
    meet_bob(&client).await;
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    // What a sync would do that says Bob's keys are to be asked for.
    let asking = async {
        for _ in 0..200 {
            if count(&server, is_invitation) > 0 {
                meet_bob(&client).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let sharing = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET);
    let (result, ()) = tokio::join!(sharing, asking);
    assert!(
        matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
        "{result:?}"
    );
    assert_eq!(count(&server, is_to_device), 0);
}

/// With the stores the app has, and with a device that Alice talks to already: then
/// the SDK has no key to ask the server for between the new identity and the sending.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_identity_on_a_known_device_stops_the_past_too() {
    let bobs = Bobs::on_one_device(2).await;
    let answering = bobs.clone();
    let state = vec![encryption(), visibility("shared")];
    let server = server_of_alice(state, None, move |request| answering.answer(request)).await;
    let (paths, client, _crypto) =
        crate::matrix::session::test_profile(&server.url, "invite-known-device").await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    have_a_past(&client, &room).await;
    meet_bob(&client).await;
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert_eq!(result, Ok(PastShared::Given));
    let is_claim = |request: &Request| request.path.ends_with("/keys/claim");
    assert_eq!(count(&server, is_claim), 1);
    assert_eq!(count(&server, is_to_device), 1);
    bobs.next_on_upload.store(true, Ordering::SeqCst);
    let result = invite(&client, ROOM, BOB, Asked::Invite, true, None, BUDGET).await;
    assert!(
        matches!(&result, Err(failed) if matches!(failed.doubt, Some(Doubt::Changed(_)))),
        "{result:?}"
    );
    assert_eq!(count(&server, is_to_device), 1);
    let told = result.unwrap_err().doubt;
    let result = invite(
        &client,
        ROOM,
        BOB,
        Asked::Invite,
        true,
        told.as_ref(),
        BUDGET,
    )
    .await;
    assert_eq!(result, Ok(PastShared::Given));
    assert_eq!(count(&server, is_to_device), 2);
    assert_eq!(count(&server, is_claim), 1);
    drop(room);
    assert!(crate::matrix::session::test_profile_closes(client, &paths).await);
    let _ = std::fs::remove_dir_all(paths.data_dir.parent().unwrap());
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

#[test]
fn an_error_that_no_request_made_is_of_the_sharing() {
    let olm = |err| matrix_sdk::Error::OlmError(Box::new(err));
    let changed = olm(OlmError::SessionRecipientCollectionError(
        SessionRecipientCollectionError::VerifiedUserChangedIdentity(vec![BOB.try_into().unwrap()]),
    ));
    let user = <&UserId>::try_from(BOB).unwrap();
    let told = |err| not_shared(Asked::Invite, user, err, Invitation::None, None);
    for err in [&changed, &matrix_sdk::Error::NoOlmMachine] {
        assert_eq!(stopped_at(err), Stopped::Before);
        assert!(!may_be_done(err));
        assert!(told(err).sharing);
    }
    assert_eq!(
        told(&changed).text,
        "Not invited. Past messages could not be shared: their identity or yours changed since \
         you verified them. Verify them again or withdraw the verification in their User info, \
         or turn sharing off."
    );
}

#[test]
fn the_debug_output_of_a_failed_invitation_holds_no_text() {
    let failed = InviteFailed {
        text: "Not invited. words of the server".into(),
        look: false,
        sharing: true,
        doubt: None,
        to_be_read: false,
    };
    assert_eq!(format!("{failed:?}"), "InviteFailed(sharing: true)");
    // Nor the key that tells one identity from another.
    let failed = InviteFailed::doubtful(
        Doubt::Changed(IdentityKey("bobs key".into())),
        Invitation::Unknown,
        Asked::Accept,
        <&UserId>::try_from(BOB).unwrap(),
    );
    assert_eq!(
        format!("{failed:?}"),
        "InviteFailed(sharing: true, Changed(IdentityKey))"
    );
}

/// An invitation to a direct chat, on a server that lets us in and then refuses the note
/// that it is one.
async fn invited_to_a_chat(join: Option<(u16, &'static str)>) -> (fake::Server, Client, Room) {
    let stripped = |kind: &str, key: &str, content: Value| json!({ "type": kind, "state_key": key, "sender": BOB, "content": content });
    let server = fake::Server::answering(
        json!({ "invite": { ROOM: { "invite_state": { "events": [
            stripped("m.room.create", "", json!({ "creator": BOB, "room_version": "10" })),
            stripped("m.room.member", BOB, json!({ "membership": "join" })),
            stripped(
                "m.room.member",
                fake::ME,
                json!({ "membership": "invite", "is_direct": true }),
            ),
        ] } } } }),
        Box::new(move |request| {
            if request.method == "PUT" && request.path.contains("/account_data/") {
                return Some(error(400, "M_UNKNOWN"));
            }
            if is_members(request) {
                return Some(Reply::Json(json!({ "chunk": [] }).to_string()));
            }
            (request.method == "POST" && request.path.contains("/join")).then(|| match join {
                Some((status, errcode)) => error(status, errcode),
                None => Reply::Json(json!({ "room_id": ROOM }).to_string()),
            })
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    assert_eq!(room.state(), RoomState::Invited);
    (server, client, room)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_accepted_is_no_failure_when_only_what_follows_fails() {
    let (server, _client, room) = invited_to_a_chat(None).await;
    let direct = DirectChats::default();
    assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
    assert_eq!(room.state(), RoomState::Joined);
    // What followed did fail: else this test shows nothing.
    assert!(
        count(&server, |r| r.method == "PUT"
            && r.path.contains("/account_data/"))
            > 0
    );
    // The same by the room's address.
    let (_server, client, _room) = invited_to_a_chat(None).await;
    let left = crate::matrix::left::LeftRooms::default();
    assert_eq!(
        crate::matrix::manage::join(&client, &left, &direct, ROOM, &[])
            .await
            .map_err(crate::matrix::manage::Failed::could_not),
        Ok(ROOM.to_owned())
    );
    // One that is refused is a failure as before.
    let (_server, _client, room) = invited_to_a_chat(Some((403, "M_FORBIDDEN"))).await;
    assert!(matches!(join(&room, &direct).await, Ok(Err(_))));
}

/// The SDK has a room among the invitations before it can say who invited. Nobody gets in in
/// between, by the invitation or by the room's address: the keys to past messages are taken from
/// whoever invited, if that is known by then.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_is_accepted_once_it_says_who_it_is_from() {
    for by_address in [false, true] {
        let syncs = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/sync") {
                    let sync = syncs.fetch_add(1, Ordering::SeqCst);
                    let mut invited = fake::invited(false);
                    let events = invited["invite_state"]["events"].as_array_mut().unwrap();
                    events.push(json!({
                        "type": "m.room.member", "state_key": BOB, "sender": BOB,
                        "content": { "membership": "join" },
                    }));
                    if sync == 0 {
                        events.retain(|event| event["state_key"] != fake::ME);
                    }
                    let rooms = json!({ "invite": { ROOM: invited } });
                    let news = json!({ "next_batch": format!("s{sync}"), "rooms": rooms });
                    return Some(Reply::Json(news.to_string()));
                }
                (request.method == "POST" && request.path.contains("/join"))
                    .then(|| Reply::Json(json!({ "room_id": ROOM }).to_string()))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        assert!(invited::read_one(&room).await.is_none());

        let direct = DirectChats::default();
        let accept = async {
            if by_address {
                let left = crate::matrix::left::LeftRooms::default();
                let joined = crate::matrix::manage::join(&client, &left, &direct, ROOM, &[]);
                assert!(joined.await.is_ok());
            } else {
                assert!(matches!(join(&room, &direct).await, Ok(Ok(()))));
            }
        };
        let hear = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let asked = count(&server, |r| r.path.contains("/join"));
            assert_eq!(asked, 0, "by address: {by_address}");
            client.sync_once(Default::default()).await.unwrap();
        };
        tokio::join!(accept, hear);
        assert_eq!(room.state(), RoomState::Joined);
        let from = client.get_pending_key_bundle_details_for_room(room.room_id());
        assert!(from.await.unwrap().is_some(), "by address: {by_address}");
    }
}

/// An invitation that never says who it is from is waited for only so long.
#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_that_cannot_be_read_holds_nobody_up_for_long() {
    let mut nameless = fake::invited(false);
    let events = nameless["invite_state"]["events"].as_array_mut().unwrap();
    events.retain(|event| event["state_key"] != fake::ME);
    let server = fake::Server::start(json!({ "invite": { ROOM: nameless } })).await;
    let client = fake::client(&server).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    assert!(invited::read_one(&room).await.is_none());
    let wait = invited::readable(&room, Duration::from_millis(50));
    let long = Duration::from_secs(20);
    assert!(tokio::time::timeout(long, wait).await.is_ok());
}
