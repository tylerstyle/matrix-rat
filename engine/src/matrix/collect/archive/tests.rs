use std::collections::HashMap;

use matrix_sdk::deserialized_responses::{
    TimelineEvent, UnableToDecryptInfo, UnableToDecryptReason,
};
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomVersionId, user_id};
use serde_json::{Value, json};

use super::*;
use crate::collect::tests::AT;
use crate::time::Zone;

pub(super) fn rules() -> RoomVersionRules {
    RoomVersionId::V11.rules().unwrap()
}

pub(super) fn plain_ev(val: Value) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> =
        serde_json::from_value(val).expect("raw sync timeline event");
    TimelineEvent::from_plaintext(raw)
}

pub(super) fn utd_ev(event_id: &str, sender: &str, ts: u64) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
        "type": "m.room.encrypted",
        "event_id": event_id,
        "sender": sender,
        "origin_server_ts": ts,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "abc",
            "sender_key": "key",
            "device_id": "DEV",
            "session_id": "sess"
        }
    }))
    .unwrap();
    TimelineEvent::from_utd(
        raw,
        UnableToDecryptInfo {
            session_id: Some("sess".to_owned()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    )
}

pub(super) fn msg_json(event_id: &str, sender: &str, ts: u64, body: &str) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": event_id,
        "sender": sender,
        "origin_server_ts": ts,
        "content": {
            "msgtype": "m.text",
            "body": body
        }
    })
}

pub(super) fn render_messages(
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
) -> (String, usize) {
    let now = crate::collect::tests::written_at();
    let stop = AtomicBool::new(false);
    let (buf, count) = super::super::tests::write_to(
        Vec::new(),
        || messages.iter().cloned(),
        members,
        since,
        cut,
        "Test Room",
        &now,
        &stop,
    )
    .unwrap();
    (String::from_utf8(buf).unwrap(), count)
}

/// The messages of `events` (oldest first) as `@alice:example.org` has them.
pub(super) async fn made_of(events: Vec<TimelineEvent>) -> Vec<Message> {
    messages_from(
        events,
        &rules(),
        None,
        user_id!("@alice:example.org"),
        &HashSet::new(),
        &Zone::Local.now(),
        &mut Profiles::default(),
        &mut Yielder::new(),
    )
    .await
}

pub(super) const BOB: &str = "@bob:example.org";

/// The deletion of the event `id` by `sender`, as the server tells it.
pub(super) fn redaction(id: &str, sender: &str, reason: Option<&str>) -> Value {
    let mut content = json!({ "redacts": id });
    if let Some(reason) = reason {
        content["reason"] = json!(reason);
    }
    json!({
        "type": "m.room.redaction", "event_id": format!("{id}-gone"), "sender": sender,
        "origin_server_ts": AT + 60_000, "redacts": id, "content": content,
    })
}

#[tokio::test]
async fn empty_room_and_state_only_room_archive_cleanly() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    // Empty room.
    let agg = aggregate_events(Vec::new(), &rules(), &mut yielder).await;
    assert!(agg.items.is_empty());
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    let (md, count) = render_messages(msgs, &[], None, None);
    assert_eq!(count, 0);
    assert!(md.contains("No messages.\n"), "{md}");

    // State-only room (create + name + filtered power_levels + member join).
    let events = vec![
        plain_ev(json!({
            "type": "m.room.create",
            "event_id": "$create",
            "sender": "@alice:example.org",
            "origin_server_ts": AT,
            "state_key": "",
            "content": { "room_version": "11" }
        })),
        plain_ev(json!({
            "type": "m.room.power_levels",
            "event_id": "$pl",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 1,
            "state_key": "",
            "content": {}
        })),
        plain_ev(json!({
            "type": "m.room.name",
            "event_id": "$name",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 2,
            "state_key": "",
            "content": { "name": "Ops" }
        })),
        plain_ev(json!({
            "type": "m.room.member",
            "event_id": "$join",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 3,
            "state_key": "@bob:example.org",
            "content": { "membership": "join", "displayname": "Bob" }
        })),
    ];
    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 3);
    let (md, count) = render_messages(msgs, &[], None, None);
    assert_eq!(count, 3);
    assert!(md.contains("alice created the room"), "{md}");
    assert!(md.contains("alice changed the room name"), "{md}");
    assert!(md.contains("bob joined"), "{md}");
}

#[test]
fn explicit_dialog_file_name_overrides_worker_clock() {
    let later = Zone::Local.at(Zone::Local
        .earliest(jiff::civil::date(2026, 11, 29).at(14, 6, 30, 0))
        .unwrap());
    let dialog_name = "Test-Lounge-2026-11-29-1405.md";
    assert_eq!(
        resolve_archive_name(
            Some(dialog_name),
            "Test Lounge",
            &crate::files::SaveTo::Download,
            &later,
        ),
        dialog_name
    );
    assert_eq!(
        resolve_archive_name(
            Some("Test-Lounge-2026-11-28.md"),
            "Test Lounge",
            &crate::files::SaveTo::Dir("/tmp".into()),
            &later,
        ),
        "Test-Lounge-2026-11-28.md"
    );
    assert_eq!(
        resolve_archive_name(
            Some("../Test-Lounge-2026-11-29-1405.md"),
            "Test Lounge",
            &crate::files::SaveTo::Download,
            &later,
        ),
        dialog_name
    );
    // Without an explicit name (legacy test path), falls back to `now`.
    assert_eq!(
        resolve_archive_name(None, "Test Lounge", &crate::files::SaveTo::Download, &later),
        "Test-Lounge-2026-11-29-1406.md"
    );
}
