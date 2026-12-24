//! Inviting someone to a room, and what they are given of the room's past.
//!
//! In an encrypted room whose history is open to new members, the SDK's own
//! `Room::invite_user_by_id` sends the invited person the keys to the past messages
//! (MSC4268), without a word: it fetches all of the room's keys from the backup, uploads
//! them as an encrypted file, tells the person's verified devices where it is, and only
//! then invites. If any of it fails, there is no invitation. So whether to share is asked
//! first ([`past_messages`]), the user decides, and an invitation without the past goes out
//! by a request of our own ([`invite_alone`]).
//!
//! The SDK's switch for this (`with_enable_share_history_on_invite`) stays on: it is the
//! same one that has us take the keys others send along with their invitations.

use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::api::client::membership::invite_user::v3::{
    InvitationRecipient, InviteUserId, Request as InviteRequest,
};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::history_visibility::HistoryVisibility;
use matrix_sdk::{Client, HttpError, Room, RoomState};
use matrix_sdk_base::crypto::{OlmError, SessionRecipientCollectionError};

use super::manage::{explain, failed, room};
use crate::rt;

/// How long it may take to find out what a room shows of its past. Everything is in the
/// store, except in a room whose encryption is not known yet: there the server is asked.
pub const LOOK: Duration = Duration::from_secs(10);

/// Said with an invitation that the server refused after the past was shared. (They cannot
/// get the messages themselves without being in the room.)
const KEYS_OUT: &str = "Their devices may already have the keys to past messages.";

/// What someone invited to a room can read of what was written before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastMessages {
    /// Encrypted, with a history open to new members: they can read it if they are sent
    /// the keys, which is the user's choice.
    Shareable,
    /// Not encrypted, with a history open to new members: they read it anyway.
    Open,
    /// The room shows them what comes after their invitation.
    FromInvite,
    /// The room shows them what comes after they join.
    FromJoin,
    /// The keys would be the user's to share, but the account has no cross-signing, without
    /// which nobody could tell that they come from the user.
    NoCrossSigning,
    /// The same, but this device is not verified: the SDK shares from verified devices
    /// only, and fails the whole invitation on any other.
    Unverified,
    /// It could not be found out.
    Unknown,
}

/// What became of the past messages with an invitation that went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastShared {
    /// The person's devices were sent the keys.
    Given,
    /// They were to be, but the person has no verified device, and others get none.
    NoVerifiedDevice,
    /// They were sent, but it could not be seen whether the person has such a device.
    Unsure,
    /// Nothing was sent: not wanted, or not possible in this room.
    No,
}

/// Why someone was not invited.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteFailed {
    /// In words for the user.
    pub text: String,
    /// It was, or may have been, the sharing of past messages that failed: without them
    /// the invitation may go through.
    pub sharing: bool,
}

/// Hand-written: the text can hold a server's words.
impl std::fmt::Debug for InviteFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "InviteFailed(sharing: {})", self.sharing)
    }
}

impl InviteFailed {
    /// The invitation itself failed, or never got as far as the past messages.
    pub(super) fn itself(text: String) -> Self {
        Self {
            text,
            sharing: false,
        }
    }
}

/// What someone invited to `room` now can read of its past.
pub(super) async fn past_messages(room: &Room) -> PastMessages {
    match rt::timeout(LOOK, look(room)).await {
        Ok(past) => past,
        Err(_) => {
            tracing::debug!(why = %crate::logsafe::TIMED_OUT, "could not tell what a room shows of its past");
            PastMessages::Unknown
        }
    }
}

async fn look(room: &Room) -> PastMessages {
    // As the SDK decides it: a room that does not say shows its history, by the
    // specification, and so does one with a setting nobody here knows.
    let visibility = room.history_visibility_or_default();
    if visibility == HistoryVisibility::Joined {
        return PastMessages::FromJoin;
    }
    if visibility == HistoryVisibility::Invited {
        return PastMessages::FromInvite;
    }
    match room.latest_encryption_state().await {
        Ok(state) if state.is_encrypted() => {}
        Ok(state) if state.is_unknown() => return PastMessages::Unknown,
        Ok(_) => return PastMessages::Open,
        Err(err) => return unknown(&err),
    }
    let encryption = room.client().encryption();
    match encryption.get_user_identity(room.own_user_id()).await {
        Ok(Some(own)) if own.is_verified() => PastMessages::Shareable,
        Ok(Some(_)) => PastMessages::Unverified,
        Ok(None) => PastMessages::NoCrossSigning,
        Err(err) => unknown(&err),
    }
}

fn unknown(err: &(dyn std::error::Error + 'static)) -> PastMessages {
    tracing::debug!(why = %crate::logsafe::kind(err), "could not tell what a room shows of its past");
    PastMessages::Unknown
}

/// Invites `user_id`, with the keys to past messages if `share` and if the room is one
/// where they can be shared. `what` names it in a failure ("invite").
///
/// `budget` is for an invitation alone. Sharing has none of ours: the invitation is its
/// last step, so giving up on it half-way could leave someone with the keys and no
/// invitation. The SDK bounds each request of it by itself (an upload by its size); in the
/// browser, which bounds none, the user can close the popup and it goes on.
pub(super) async fn invite(
    client: &Client,
    room_id: &str,
    user_id: &str,
    what: &'static str,
    share: bool,
    budget: Duration,
) -> Result<PastShared, InviteFailed> {
    let room = room(client, room_id).map_err(InviteFailed::itself)?;
    let user = UserId::parse(user_id)
        .map_err(|_| InviteFailed::itself(format!("Could not {what}: that is not a user ID.")))?;
    // Looked at again, whatever the popup said: where nothing can be shared, the SDK's way
    // would still ask the backup, or fail for want of a verified device.
    if share && past_messages(&room).await == PastMessages::Shareable {
        return match room.invite_user_by_id(&user).await {
            Ok(()) => Ok(given(client, &user).await),
            Err(err) => {
                let mut failed = not_shared(what, &err);
                // The keys go out before the invitation, so a refused one comes too late.
                if stopped_at(&err) == Stopped::Invitation
                    && given(client, &user).await != PastShared::NoVerifiedDevice
                {
                    failed.text = format!("{}. {KEYS_OUT}", failed.text.trim_end_matches('.'));
                }
                Err(failed)
            }
        };
    }
    match rt::timeout(budget, invite_alone(&room, &user)).await {
        Ok(Ok(())) => Ok(PastShared::No),
        Ok(Err(err)) => Err(InviteFailed::itself(failed(what, &err))),
        Err(_) => {
            tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not {what}");
            Err(InviteFailed::itself(format!(
                "Could not {what}: {}",
                super::requests::TOO_SLOW
            )))
        }
    }
}

/// Invites `user` and gives them nothing of the past: what the SDK's
/// `invite_user_by_id_without_sharing_history` does, which it keeps to itself.
pub(super) async fn invite_alone(room: &Room, user: &UserId) -> matrix_sdk::Result<()> {
    let recipient = InvitationRecipient::UserId(InviteUserId::new(user.to_owned()));
    let request = InviteRequest::new(room.room_id().to_owned(), recipient);
    room.client().send(request).await?;
    // A message is encrypted for the members known here. One sent before the sync tells of
    // the invitation would be unreadable for the person invited, for good: so the server is
    // asked for the members again before the next message goes out.
    room.mark_members_missing();
    Ok(())
}

/// Whether the keys sent with an invitation went to anyone: the SDK gives them only to
/// devices that their owner has verified, and does not say when there was none.
async fn given(client: &Client, user: &UserId) -> PastShared {
    match client.encryption().get_user_devices(user).await {
        Ok(devices) => {
            let mut given = PastShared::NoVerifiedDevice;
            for device in devices.devices().filter(|d| d.is_cross_signed_by_owner()) {
                if !device.is_dehydrated() {
                    return PastShared::Given;
                }
                // They went to a stored device that waits for its owner's next login
                // (MSC3814). Whether that login makes something of them is up to its app:
                // ours cannot either (matrix-rust-sdk issue 7262).
                given = PastShared::Unsure;
            }
            given
        }
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not look at an invited person's devices");
            PastShared::Unsure
        }
    }
}

/// Which part of an invitation with past messages failed, as far as its error tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    /// Sharing the past: the invitation was not sent.
    Sharing,
    /// The invitation, after the past was shared.
    Invitation,
    Either,
}

/// The SDK returns one kind of error for all the steps. The invitation is a single
/// request, so an error that is not a request's is of the sharing; one that never got an
/// answer names its address; and of what a server answers, some is said of one step only.
fn stopped_at(err: &matrix_sdk::Error) -> Stopped {
    let matrix_sdk::Error::Http(http) = err else {
        return Stopped::Sharing;
    };
    if let HttpError::Reqwest(unanswered) = &**http {
        return match unanswered.url() {
            Some(url) if url.path().ends_with("/invite") => Stopped::Invitation,
            Some(_) => Stopped::Sharing,
            None => Stopped::Either,
        };
    }
    match err.client_api_error_kind() {
        // What a server says to an invitation it does not allow. (It can say the first to
        // an upload too; its own words, which are shown, tell.)
        Some(
            ErrorKind::Forbidden
            | ErrorKind::InviteBlocked
            | ErrorKind::BadState
            | ErrorKind::UnsupportedRoomVersion
            | ErrorKind::IncompatibleRoomVersion(_),
        ) => Stopped::Invitation,
        // The file with the keys, and the backup they come from.
        Some(ErrorKind::TooLarge | ErrorKind::WrongRoomKeysVersion(_)) => Stopped::Sharing,
        Some(_) | None => Stopped::Either,
    }
}

/// What the user is told when an invitation with past messages failed.
fn not_shared(what: &'static str, err: &matrix_sdk::Error) -> InviteFailed {
    let start = match stopped_at(err) {
        Stopped::Invitation => return InviteFailed::itself(failed(what, err)),
        Stopped::Sharing => "Not invited. Past messages could not be shared",
        Stopped::Either => "Could not share past messages or send the invitation",
    };
    tracing::warn!(why = %crate::logsafe::kind(err), "could not {what} with past messages");
    let (why, instead) = if is_changed_identity(err) {
        (
            "this person's identity changed since you verified them".to_owned(),
            "Verify them again",
        )
    } else {
        (explain(err), "Try again")
    };
    let why = why.trim_end_matches('.');
    InviteFailed {
        text: format!("{start}: {why}. {instead}, or turn sharing off."),
        sharing: true,
    }
}

/// Whether the keys were kept back because the invited person, whom the user had verified,
/// has another identity now.
fn is_changed_identity(err: &matrix_sdk::Error) -> bool {
    matches!(
        err,
        matrix_sdk::Error::OlmError(olm) if matches!(
            &**olm,
            OlmError::SessionRecipientCollectionError(
                SessionRecipientCollectionError::VerifiedUserChangedIdentity(_)
            )
        )
    )
}

/// Joins `room` (accepts its invitation).
pub(super) async fn join(room: &Room) -> matrix_sdk::Result<()> {
    let before = room.state();
    match room.join().await {
        Err(err) if went_in(before, room, &err) => Ok(()),
        joined => joined,
    }
}

/// Whether a join that failed with `err` put the account into `room` all the same;
/// `before` is the room's state before it (one that was joined already tells nothing).
///
/// Once in, the SDK marks the room as a direct chat if it is one, and takes the keys to
/// past messages that came with the invitation. When one of these fails it returns that
/// error in place of the room it joined.
pub(super) fn went_in(before: RoomState, room: &Room, err: &matrix_sdk::Error) -> bool {
    let joined = before != RoomState::Joined && room.state() == RoomState::Joined;
    if joined {
        tracing::warn!(why = %crate::logsafe::kind(err), "joined a room, but not all that follows was done");
    }
    joined
}

#[cfg(test)]
pub(in crate::matrix) mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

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
        let made = machine.bootstrap_cross_signing(false).await.unwrap();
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

    fn is_invitation(request: &Request) -> bool {
        request.method == "POST" && request.path.ends_with(&format!("/rooms/{ROOM}/invite"))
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

    pub(in crate::matrix) fn count(
        server: &fake::Server,
        which: impl Fn(&Request) -> bool,
    ) -> usize {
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
        let invited = Arc::new(AtomicBool::new(false));
        let server = fake::Server::answering(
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
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
        (server, client, room)
    }

    /// Alice as [`alice_in`], her device verified, in an encrypted room with an open history
    /// that has a message in it.
    async fn alice_with_a_past(
        bob: Option<Keys>,
        first: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> (fake::Server, Client, Room) {
        let state = vec![encryption(), visibility("shared")];
        let (server, client, room) = alice_in(state, bob, first).await;
        client
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .unwrap();
        say(&room, "before").await;
        assert_eq!(past_messages(&room).await, PastMessages::Shareable);
        assert_eq!(count(&server, is_to_device), 0);
        (server, client, room)
    }

    pub(in crate::matrix) async fn say(room: &Room, text: &str) {
        room.send(RoomMessageEventContent::text_plain(text))
            .await
            .unwrap();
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
            assert_eq!(past_messages(&room).await, expected, "{shown}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn past_messages_are_sent_before_the_invitation() {
        let bob = keys_of(BOB, "BOBDEVICE").await;
        let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
        let result = invite(&client, ROOM, BOB, "invite", true, BUDGET).await;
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
        let result = invite(&client, ROOM, BOB, "invite", true, BUDGET).await;
        assert_eq!(result, Ok(PastShared::NoVerifiedDevice));
        assert_eq!(count(&server, is_to_device), 0);
        assert_eq!(count(&server, is_invitation), 1);
    }

    /// The keys went out, so neither "they got nothing" nor "they have it" is true.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_that_went_to_a_stored_device_alone_are_not_said_to_have_arrived() {
        let bob = stored_keys_of(BOB).await;
        let (server, client, _room) = alice_with_a_past(Some(bob), |_| None).await;
        let result = invite(&client, ROOM, BOB, "invite", true, BUDGET).await;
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
        let result = invite(&client, ROOM, BOB, "invite", false, BUDGET).await;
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
        client.encryption().request_user_identity(me).await.unwrap();
        say(&room, "before").await;
        assert_eq!(past_messages(&room).await, PastMessages::Unverified);
        let result = invite(&client, ROOM, BOB, "invite", true, BUDGET).await;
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
            // Said of the file or of the invitation: no more is claimed than is known.
            (
                400,
                "M_UNKNOWN",
                "Could not share past messages or send the invitation: ",
            ),
        ] {
            let bob = keys_of(BOB, "BOBDEVICE").await;
            let (server, client, _room) = alice_with_a_past(Some(bob), move |request| {
                is_upload(request).then(|| error(status, errcode))
            })
            .await;
            let failed = invite(&client, ROOM, BOB, "invite", true, BUDGET)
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
            let result = invite(&client, ROOM, BOB, "invite", false, BUDGET).await;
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
            let failed = invite(&client, ROOM, BOB, "invite", share, BUDGET)
                .await
                .unwrap_err();
            assert_eq!(failed.text, text);
            assert!(!failed.sharing);
            assert_eq!(count(&server, is_to_device) > 0, share && device);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invitation_alone_is_given_up_on_when_the_server_is_silent() {
        let (_server, client, _room) = alice_in(vec![], None, |request| {
            is_invitation(request).then_some(Reply::Never)
        })
        .await;
        let budget = Duration::from_millis(200);
        let failed = invite(&client, ROOM, BOB, "invite", false, budget)
            .await
            .unwrap_err();
        assert!(!failed.sharing);
        assert!(failed.text.contains(crate::matrix::requests::TOO_SLOW));
    }

    #[test]
    fn an_error_that_no_request_made_is_of_the_sharing() {
        let olm = |err| matrix_sdk::Error::OlmError(Box::new(err));
        let changed = olm(OlmError::SessionRecipientCollectionError(
            SessionRecipientCollectionError::VerifiedUserChangedIdentity(vec![
                BOB.try_into().unwrap(),
            ]),
        ));
        for err in [&changed, &matrix_sdk::Error::NoOlmMachine] {
            assert_eq!(stopped_at(err), Stopped::Sharing);
            assert!(not_shared("invite", err).sharing);
        }
        assert_eq!(
            not_shared("invite", &changed).text,
            "Not invited. Past messages could not be shared: this person's identity changed \
             since you verified them. Verify them again, or turn sharing off."
        );
    }

    #[test]
    fn the_debug_output_of_a_failed_invitation_holds_no_text() {
        let failed = InviteFailed {
            text: "Not invited. words of the server".into(),
            sharing: true,
        };
        assert_eq!(format!("{failed:?}"), "InviteFailed(sharing: true)");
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
        join(&room).await.unwrap();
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
            crate::matrix::manage::join(&client, &left, ROOM, &[]).await,
            Ok(ROOM.to_owned())
        );
        // One that is refused is a failure as before.
        let (_server, _client, room) = invited_to_a_chat(Some((403, "M_FORBIDDEN"))).await;
        assert!(join(&room).await.is_err());
    }

    /// End-to-end against a local homeserver that registers with a token: Ann writes in an
    /// encrypted room with an open history and invites Bob with past messages and Carol
    /// without. Bob reads the old message without a restart, Carol does not, and both read
    /// the next one.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn bob_invited_with_past_messages_reads_them_and_carol_invited_without_does_not() {
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, Password, UserIdentifier};
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::room::history_visibility::RoomHistoryVisibilityEventContent;
        use matrix_sdk::ruma::events::{EmptyStateKey, InitialStateEvent};
        use matrix_sdk_ui::timeline::RoomExt as _;

        const PASSWORD: &str = "pass1234";

        /// A new account, its device verified by its own identity, syncing.
        async fn account(name: &str) -> (Client, tokio::task::JoinHandle<()>) {
            let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
                .unwrap_or_else(|_| "http://127.0.0.1:6167".into());
            let token =
                std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or_else(|_| "devtoken".into());
            let client = crate::matrix::collect::tests::register_and_login_test_user(
                &homeserver,
                name,
                PASSWORD,
                &token,
                false,
            )
            .await;
            client.sync_once(SyncSettings::default()).await.unwrap();
            let encryption = client.encryption();
            if let Err(err) = encryption.bootstrap_cross_signing(None).await {
                let asked = err
                    .as_uiaa_response()
                    .expect("cross-signing")
                    .session
                    .clone();
                let user = UserIdentifier::Matrix(
                    matrix_sdk::ruma::api::client::uiaa::MatrixUserIdentifier::new(name.to_owned()),
                );
                let mut password = Password::new(user, PASSWORD.to_owned());
                password.session = asked;
                encryption
                    .bootstrap_cross_signing(Some(AuthData::Password(password)))
                    .await
                    .unwrap();
            }
            let syncing = client.clone();
            let sync = tokio::spawn(async move {
                let _ = syncing.sync(SyncSettings::default()).await;
            });
            (client, sync)
        }

        /// The texts `client` can read in the room now, the older ones asked for.
        async fn readable(client: &Client, room_id: &RoomId) -> Vec<String> {
            let room = client.get_room(room_id).unwrap();
            let timeline = room.timeline().await.unwrap();
            let _ = timeline.paginate_backwards(50).await;
            timeline
                .items()
                .await
                .iter()
                .filter_map(|item| Some(item.as_event()?.content().as_message()?.body().to_owned()))
                .collect()
        }

        /// Waits until `client` reads `wanted` in the room.
        async fn reads(client: &Client, room_id: &RoomId, wanted: &str) -> bool {
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if readable(client, room_id).await.iter().any(|t| t == wanted) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            })
            .await
            .is_ok()
        }

        /// Accepts the invitation to the room once the sync tells of it.
        async fn accept(client: &Client, room_id: &RoomId) {
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(room) = client.get_room(room_id)
                        && room.state() == RoomState::Invited
                    {
                        return join(&room).await.unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("no invitation came");
        }

        let suffix = format!(
            "{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let (ann, ann_sync) = account(&format!("past_a_{suffix}")).await;
        let (bob, bob_sync) = account(&format!("past_b_{suffix}")).await;
        let (carol, carol_sync) = account(&format!("past_c_{suffix}")).await;

        let mut create = CreateRoom::new();
        create.initial_state = vec![
            InitialStateEvent::new(
                EmptyStateKey,
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
            InitialStateEvent::new(
                EmptyStateKey,
                RoomHistoryVisibilityEventContent::new(HistoryVisibility::Shared),
            )
            .to_raw_any(),
        ];
        let room = ann.create_room(create).await.unwrap();
        let room_id = room.room_id().to_owned();
        tokio::time::timeout(Duration::from_secs(30), async {
            while past_messages(&room).await != PastMessages::Shareable {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the room's history cannot be shared");
        say(&room, "the old message").await;

        let id = |client: &Client| client.user_id().unwrap().to_string();
        assert_eq!(
            invite(&ann, room_id.as_str(), &id(&bob), "invite", true, BUDGET).await,
            Ok(PastShared::Given)
        );
        assert_eq!(
            invite(&ann, room_id.as_str(), &id(&carol), "invite", false, BUDGET).await,
            Ok(PastShared::No)
        );
        accept(&bob, &room_id).await;
        accept(&carol, &room_id).await;
        assert!(reads(&bob, &room_id, "the old message").await);

        say(&room, "the next message").await;
        assert!(reads(&bob, &room_id, "the next message").await);
        assert!(reads(&carol, &room_id, "the next message").await);
        // By now she has all she will get.
        let hers = readable(&carol, &room_id).await;
        assert!(
            !hers.iter().any(|text| text == "the old message"),
            "{hers:?}"
        );

        for sync in [ann_sync, bob_sync, carol_sync] {
            sync.abort();
        }
        for client in [&ann, &bob, &carol] {
            let _ = client.get_room(&room_id).unwrap().leave().await;
            let _ = client.matrix_auth().logout().await;
        }
    }
}
