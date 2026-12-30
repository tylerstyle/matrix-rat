//! Messages and their edits as the SDK hands them over, made up for tests.

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{
    AlgorithmInfo, DecryptedRoomEvent, EncryptionInfo, TimelineEvent, UnableToDecryptInfo,
    UnableToDecryptReason, UnsignedDecryptionResult, UnsignedEventLocation, VerificationState,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk_base::event_cache::store::EventCacheStoreLockState;
use serde_json::{Value, json};

/// Who wrote all of it.
pub const ANN: &str = "@ann:localhost";

/// How an event came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Came {
    Encrypted,
    InTheClear,
}

pub fn encryption() -> EncryptionInfo {
    EncryptionInfo {
        sender: ANN.try_into().unwrap(),
        sender_device: None,
        forwarder: None,
        algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
            curve25519_key: "key".into(),
            sender_claimed_keys: Default::default(),
            session_id: Some("session".into()),
        },
        verification_state: VerificationState::Verified,
    }
}

pub fn text(body: &str) -> Value {
    json!({ "msgtype": "m.text", "body": body })
}

/// The message `id`.
pub fn message(id: &str, content: Value) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": ANN,
        "origin_server_ts": 1_000,
        "content": content,
    })
}

/// The edit `id`, sent at `at`, that makes `content` of the message `of`.
pub fn edit(id: &str, of: &str, at: u64, content: Value) -> Value {
    let mut whole = content.clone();
    whole["body"] = json!(format!(
        "* {}",
        content["body"].as_str().unwrap_or_default()
    ));
    whole["m.new_content"] = content;
    whole["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": of });
    let mut event = message(id, whole);
    event["origin_server_ts"] = json!(at);
    event
}

pub fn event(event: &Value, came: Came) -> TimelineEvent {
    let json = event.to_string();
    match came {
        Came::InTheClear => TimelineEvent::from_plaintext(Raw::from_json_string(json).unwrap()),
        Came::Encrypted => TimelineEvent::from_decrypted(
            DecryptedRoomEvent {
                event: Raw::from_json_string(json).unwrap(),
                encryption_info: encryption().into(),
                unsigned_encryption_info: None,
            },
            None,
        ),
    }
}

/// The message `id` as it comes when there is no key for it.
pub fn locked(id: &str) -> TimelineEvent {
    let mut event = message(
        id,
        json!({
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "sealed",
            "device_id": "DEVICE",
            "sender_key": "key",
            "session_id": "session",
        }),
    );
    event["type"] = json!("m.room.encrypted");
    TimelineEvent::from_utd(
        Raw::from_json_string(event.to_string()).unwrap(),
        UnableToDecryptInfo {
            session_id: Some("session".into()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    )
}

/// `message` with `edit` sent along by the server. `edit_came` is what the SDK found
/// when it decrypted the edit together with an encrypted message.
pub fn with_edit_along(
    mut message: Value,
    came: Came,
    edit: &Value,
    edit_came: Option<UnsignedDecryptionResult>,
) -> TimelineEvent {
    message["unsigned"] = json!({ "m.relations": { "m.replace": edit } });
    let mut event = event(&message, came);
    if let matrix_sdk::deserialized_responses::TimelineEventKind::Decrypted(decrypted) =
        &mut event.kind
    {
        decrypted.unsigned_encryption_info =
            edit_came.map(|came| [(UnsignedEventLocation::RelationsReplace, came)].into());
    }
    event
}

/// Puts `events` into the event cache of `room`.
pub async fn keep(room: &Room, events: &[TimelineEvent]) {
    let client = room.client();
    let (EventCacheStoreLockState::Clean(store) | EventCacheStoreLockState::Dirty(store)) =
        client.event_cache_store().lock().await.unwrap();
    for event in events {
        store
            .save_event(room.room_id(), event.clone())
            .await
            .unwrap();
    }
}
