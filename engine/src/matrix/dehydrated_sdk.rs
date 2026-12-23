//! What matrix-sdk 0.21.0 does when a stored ("dehydrated", MSC3814) device is emptied,
//! as far as the feature has to work around it. Not a test of ours: it fails once the
//! SDK does better, and then the way around it can go.

use std::collections::BTreeMap;

use matrix_sdk::ruma::api::client::keys::{claim_keys, get_keys};
use matrix_sdk::ruma::events::{AnyMessageLikeEventContent, AnyToDeviceEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomId, TransactionId, UserId, device_id};
use matrix_sdk_base::crypto::store::types::DehydratedDeviceKey;
use matrix_sdk_base::crypto::{
    DecryptionSettings, EncryptionSettings, OlmMachine, TrustRequirement,
};
use serde_json::{Value, json};

const ME: &str = "@me:localhost";
const ROOM: &str = "!room:localhost";
const SETTINGS: DecryptionSettings = DecryptionSettings {
    sender_device_trust_requirement: TrustRequirement::Untrusted,
};

/// Message number `n` of `sender`'s session, encrypted.
async fn message(sender: &OlmMachine, n: usize) -> Value {
    let plain = json!({ "msgtype": "m.text", "body": format!("message {n}") });
    let plain = Raw::<AnyMessageLikeEventContent>::from_json_string(plain.to_string()).unwrap();
    let encrypted = sender
        .encrypt_room_event_raw(<&RoomId>::try_from(ROOM).unwrap(), "m.room.message", &plain)
        .await
        .unwrap();
    json!({
        "type": "m.room.encrypted", "event_id": format!("$message-{n}"), "sender": ME,
        "origin_server_ts": 1_795_000_000_000u64,
        "content": serde_json::from_str::<Value>(encrypted.content.json().get()).unwrap(),
    })
}

async fn reads(machine: &OlmMachine, message: &Value) -> bool {
    machine
        .decrypt_room_event(
            &Raw::from_json_string(message.to_string()).unwrap(),
            <&RoomId>::try_from(ROOM).unwrap(),
            &SETTINGS,
        )
        .await
        .is_ok()
}

/// A device that has a room key from the session's first message on empties the stored
/// device, which was given the same key later, from the third message on. The SDK writes
/// the later copy over the earlier one (`RehydratedDevice::receive_events` saves without
/// the merge that an import or a sync goes through), so that messages this device could
/// read, it no longer can.
#[tokio::test(flavor = "multi_thread")]
async fn the_sdk_writes_a_later_copy_of_a_room_key_over_an_earlier_one() {
    let me = <&UserId>::try_from(ME).unwrap();
    let room = <&RoomId>::try_from(ROOM).unwrap();
    // The sender: its session has three messages before it learns of the stored device.
    let sender = OlmMachine::new(me, device_id!("SENDER")).await;
    sender.bootstrap_cross_signing(false).await.unwrap();
    sender
        .share_room_key(room, std::iter::empty(), EncryptionSettings::default())
        .await
        .unwrap();
    let first = message(&sender, 0).await;
    let _ = message(&sender, 1).await;
    let _ = message(&sender, 2).await;
    // The live device has the key from the first message on.
    let live = OlmMachine::new(me, device_id!("LIVE")).await;
    let keys = sender.store().export_room_keys(|_| true).await.unwrap();
    live.store()
        .import_exported_room_keys(keys, |_, _| {})
        .await
        .unwrap();
    assert!(reads(&live, &first).await);

    // The stored device, and the sender giving it the session's key.
    let key = DehydratedDeviceKey::new();
    let stored = sender.dehydrated_devices().create().await.unwrap();
    let upload = stored
        .keys_for_upload("Stored".to_owned(), &key)
        .await
        .unwrap();
    let id = upload.device_id.clone();
    let mut devices = get_keys::v3::Response::new();
    devices.device_keys = BTreeMap::from([(
        me.to_owned(),
        BTreeMap::from([(id.clone(), upload.device_keys.clone())]),
    )]);
    sender
        .mark_request_as_sent(&TransactionId::new(), &devices)
        .await
        .unwrap();
    let (claim, _) = sender
        .get_missing_sessions(std::iter::once(me))
        .await
        .unwrap()
        .expect("no session with the stored device yet");
    let claimed = claim_keys::v3::Response::new(BTreeMap::from([(
        me.to_owned(),
        BTreeMap::from([(
            id.clone(),
            upload.one_time_keys.clone().into_iter().take(1).collect(),
        )]),
    )]));
    sender.mark_request_as_sent(&claim, &claimed).await.unwrap();
    let sent = sender
        .share_room_key(room, std::iter::once(me), EncryptionSettings::default())
        .await
        .unwrap();
    let content = sent
        .iter()
        .flat_map(|request| request.messages.values())
        .flat_map(|devices| devices.values())
        .next()
        .expect("the key was sent to the stored device");
    let event = json!({
        "type": "m.room.encrypted", "sender": ME,
        "content": serde_json::from_str::<Value>(content.json().get()).unwrap(),
    });
    let fourth = message(&sender, 3).await;
    assert_eq!(
        first["content"]["session_id"], fourth["content"]["session_id"],
        "one session all along"
    );

    // The live device empties it.
    let emptied = live
        .dehydrated_devices()
        .rehydrate(&key, &id, upload.device_data)
        .await
        .unwrap()
        .receive_events(
            vec![Raw::<AnyToDeviceEvent>::from_json_string(event.to_string()).unwrap()],
            &SETTINGS,
        )
        .await
        .unwrap();
    assert_eq!(emptied.len(), 1);
    assert!(reads(&live, &fourth).await);
    assert!(
        !reads(&live, &first).await,
        "the SDK merges now: the way around it can go"
    );
}
