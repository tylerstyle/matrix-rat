//! The homeserver's notification (`POST /_matrix/push/v1/notify`, the Push Gateway API)
//! as the gateway reads it, and the little it keeps of it.
//!
//! What a server sends (Tuwunel's, as Synapse's): the event's and the room's ids, the
//! room's name, its alias, the sender and their display name, the event's type and its
//! `content` (in an encrypted room its ciphertext, elsewhere the message itself), the
//! priority, the unread counts, and the devices (pushers) to notify. The gateway reads
//! the ids, the two names, the priority, the unread count and the devices; `content`
//! and the rest are never read into memory as values (serde skips what is not named).
//!
//! A notification without an event (only new counts, which a server sends when the
//! unread total changes) is answered and dropped: a push the browser would have to show
//! for nothing (iOS takes a subscription away after three silent ones).

use serde::Deserialize;
use unicode_segmentation::UnicodeSegmentation;

use crate::push::{MAX_PAYLOAD, Payload};
use crate::text;

/// How many devices one notification may name. A server sends one per pusher.
pub const MAX_DEVICES: usize = 8;

/// Matrix ids are at most 255 bytes.
const MAX_ID: usize = 255;

/// A room's or a sender's name in the payload: at most this many columns ...
const NAME_COLUMNS: usize = 64;
/// ... and this many bytes (a name of zero-width marks has hardly any columns).
const NAME_BYTES: usize = 256;

/// The request's body.
#[derive(Deserialize)]
struct Body {
    notification: Wire,
}

/// The notification as it comes. Fields that may be absent may also be `null`.
#[derive(Deserialize)]
struct Wire {
    event_id: Option<String>,
    room_id: Option<String>,
    room_name: Option<String>,
    sender_display_name: Option<String>,
    prio: Option<Priority>,
    counts: Option<Counts>,
    devices: Vec<WireDevice>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Priority {
    High,
    Low,
}

#[derive(Deserialize)]
struct Counts {
    unread: Option<u64>,
}

#[derive(Deserialize)]
struct WireDevice {
    app_id: String,
    pushkey: String,
    /// The pusher's data (minus its `url`); read as a subscription later, so that a
    /// device with bad data is that device's problem, not the whole request's.
    data: Option<serde_json::Value>,
}

/// What the gateway makes of a notification.
#[derive(Debug)]
pub enum Notify {
    /// Only counts: answered, nothing sent.
    CountOnly,
    /// About an event: this goes to the devices.
    Event(Notification),
}

/// A notification about an event: what each device gets, and which devices.
pub struct Notification {
    pub payload: Payload,
    /// The payload as it is sent (JSON, at most [`MAX_PAYLOAD`] bytes).
    pub json: Vec<u8>,
    /// The server's priority was `high` (its default): the push service may wake the
    /// device for it.
    pub urgent: bool,
    pub devices: Vec<Device>,
}

/// Hand-written: the payload names the room and the sender; the devices are the
/// browsers' keys and addresses.
impl std::fmt::Debug for Notification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notification")
            .field("payload", &self.payload)
            .field("urgent", &self.urgent)
            .field("devices", &self.devices.len())
            .finish_non_exhaustive()
    }
}

/// A device (a pusher) as the server named it.
pub struct Device {
    pub app_id: String,
    pub pushkey: String,
    pub data: Option<serde_json::Value>,
}

/// Hand-written: the pushkey is the browser's key, the data its address and secret.
impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Device")
    }
}

/// Why a request is refused (400). Fixed words: the parser's own text would quote the
/// request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not JSON at all, or cut off.
    NotJson,
    /// JSON, but not a notification: a field missing or of the wrong type.
    Shape,
    /// More devices than [`MAX_DEVICES`].
    TooManyDevices,
    /// An event or room id that is not one.
    BadId,
}

impl Refused {
    /// The Matrix error code and the words of the answer (and of the log).
    pub fn says(self) -> (&'static str, &'static str) {
        match self {
            Self::NotJson => ("M_NOT_JSON", "the body is not JSON"),
            Self::Shape => ("M_BAD_JSON", "the body is not a notification"),
            Self::TooManyDevices => ("M_BAD_JSON", "too many devices"),
            Self::BadId => ("M_BAD_JSON", "an id is not a Matrix id"),
        }
    }
}

/// Reads a notification's body (already bounded in size).
pub fn parse(body: &[u8]) -> Result<Notify, Refused> {
    let Body { notification: wire } = serde_json::from_slice(body).map_err(|err| {
        if err.is_data() {
            Refused::Shape
        } else {
            Refused::NotJson
        }
    })?;
    if wire.devices.len() > MAX_DEVICES {
        return Err(Refused::TooManyDevices);
    }
    let event_id = id(wire.event_id, '$')?;
    let room_id = id(wire.room_id, '!')?;
    if event_id.is_none() {
        return Ok(Notify::CountOnly);
    }
    let mut payload = Payload {
        room_id,
        event_id,
        room_name: wire.room_name.as_deref().and_then(name),
        sender_display_name: wire.sender_display_name.as_deref().and_then(name),
        unread: wire.counts.and_then(|counts| counts.unread).unwrap_or(0),
    };
    let json = small_json(&mut payload);
    Ok(Notify::Event(Notification {
        payload,
        json,
        urgent: wire.prio != Some(Priority::Low),
        devices: wire
            .devices
            .into_iter()
            .map(|device| Device {
                app_id: device.app_id,
                pushkey: device.pushkey,
                data: device.data,
            })
            .collect(),
    }))
}

/// An id as it came, if it looks like a Matrix id of its kind: its sigil, at most 255
/// bytes, nothing that is not text.
fn id(value: Option<String>, sigil: char) -> Result<Option<String>, Refused> {
    match value {
        None => Ok(None),
        Some(id)
            if id.len() > 1
                && id.len() <= MAX_ID
                && id.starts_with(sigil)
                && !id
                    .chars()
                    .any(|c| c.is_whitespace() || text::unsafe_char(c)) =>
        {
            Ok(Some(id))
        }
        Some(_) => Err(Refused::BadId),
    }
}

/// A name for the payload: one line, no control characters, cut to
/// [`NAME_COLUMNS`] columns and [`NAME_BYTES`] bytes. `None` for a name that shows
/// nothing.
fn name(raw: &str) -> Option<String> {
    let line = text::sanitize_line(raw);
    let line = line.trim();
    if text::is_blank(line) {
        return None;
    }
    let cut = text::truncate(line, NAME_COLUMNS);
    if cut.len() <= NAME_BYTES {
        return Some(cut);
    }
    let mut out = String::new();
    for grapheme in cut.graphemes(true) {
        if out.len() + grapheme.len() + '…'.len_utf8() > NAME_BYTES {
            break;
        }
        out.push_str(grapheme);
    }
    out.push('…');
    Some(out)
}

/// The payload as JSON, never over [`MAX_PAYLOAD`] bytes. The ids and names are
/// bounded so that it always fits; should it not, the names go first, then the ids
/// (what is left still makes a notification).
fn small_json(payload: &mut Payload) -> Vec<u8> {
    let fits = |payload: &Payload| {
        serde_json::to_vec(payload)
            .ok()
            .filter(|json| json.len() <= MAX_PAYLOAD)
    };
    if let Some(json) = fits(payload) {
        return json;
    }
    payload.room_name = None;
    payload.sender_display_name = None;
    if let Some(json) = fits(payload) {
        return json;
    }
    payload.room_id = None;
    payload.event_id = None;
    fits(payload).unwrap_or_else(|| b"{}".to_vec())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A notification as Tuwunel 2.1 sends one for a message in an encrypted room
    /// (ruma's `send_event_notification` request: `prio` left out when high, `tweaks`
    /// as an object, `pushkey_ts` in seconds, the pusher's data without its `url`).
    pub(crate) fn tuwunel_notify(devices: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "notification": {
                "event_id": "$3957tyerfgewrf384",
                "room_id": "!slw48wfj34rtnrf:example.org",
                "type": "m.room.encrypted",
                "sender": "@exampleuser:example.org",
                "sender_display_name": "Major Tom",
                "room_name": "Mission Control",
                "room_alias": "#exampleroom:example.org",
                "content": {
                    "algorithm": "m.megolm.v1.aes-sha2",
                    "ciphertext": "AwgAEnACgAkLmt6qF84IK++J7UDH2Za1YVchHyprqTqsg",
                    "device_id": "RJYKSTBOIE",
                    "sender_key": "IlRMeOPX2e0MurIyfWEucYBRVOEEUMrOHqn/8mLqMjA",
                    "session_id": "X3lUlvLELLYxeTx4yOVu6UDpasGEVO0Jbu+QFnm0cKQ"
                },
                "counts": { "unread": 2 },
                "devices": devices
            }
        })
    }

    pub(crate) fn device(pushkey: &str) -> serde_json::Value {
        serde_json::json!({
            "app_id": "de.tergelius.matrix_rat.web",
            "pushkey": pushkey,
            "pushkey_ts": 1765000000,
            "data": {
                "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
                "auth": "BTBZMqHH6r4Tts7J_aSIgg"
            },
            "tweaks": { "sound": "default", "highlight": false }
        })
    }

    fn parse_json(json: &serde_json::Value) -> Result<Notify, Refused> {
        parse(&serde_json::to_vec(json).unwrap())
    }

    fn event(json: &serde_json::Value) -> Notification {
        match parse_json(json) {
            Ok(Notify::Event(notification)) => notification,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_tuwunel_notify_is_read_and_its_content_is_left_behind() {
        let notification = event(&tuwunel_notify(serde_json::json!([device("KEY")])));
        assert_eq!(
            notification.payload,
            Payload {
                room_id: Some("!slw48wfj34rtnrf:example.org".into()),
                event_id: Some("$3957tyerfgewrf384".into()),
                room_name: Some("Mission Control".into()),
                sender_display_name: Some("Major Tom".into()),
                unread: 2,
            }
        );
        // `prio` left out means high, as the spec says.
        assert!(notification.urgent);
        assert_eq!(notification.devices.len(), 1);
        let first = &notification.devices[0];
        assert_eq!(first.app_id, "de.tergelius.matrix_rat.web");
        assert_eq!(first.pushkey, "KEY");
        assert_eq!(
            first.data.as_ref().unwrap()["endpoint"],
            "https://fcm.googleapis.com/fcm/send/abc"
        );
        // What goes to the device is the payload alone: nothing of the content, the
        // sender's id, the alias or the event's type.
        let sent = String::from_utf8(notification.json.clone()).unwrap();
        assert_eq!(
            serde_json::from_str::<Payload>(&sent).unwrap(),
            notification.payload
        );
        for gone in [
            "ciphertext",
            "AwgAEnAC",
            "megolm",
            "RJYKSTBOIE",
            "@exampleuser",
            "#exampleroom",
            "m.room.encrypted",
            "content",
            "sender\"",
        ] {
            assert!(!sent.contains(gone), "{gone} in {sent}");
        }

        // A message in a room without encryption carries its text in `content`: it is
        // left behind just the same. `prio` low is not urgent.
        let mut plain = tuwunel_notify(serde_json::json!([device("KEY")]));
        plain["notification"]["type"] = "m.room.message".into();
        plain["notification"]["content"] =
            serde_json::json!({"msgtype": "m.text", "body": "the launch codes"});
        plain["notification"]["prio"] = "low".into();
        let notification = event(&plain);
        assert!(!notification.urgent);
        assert!(!String::from_utf8_lossy(&notification.json).contains("launch"));

        // Fields that are left out, or `null`, are absent; the count is then 0.
        let bare = serde_json::json!({"notification": {
            "event_id": "$e", "room_id": null, "room_name": null, "counts": null,
            "prio": "high", "devices": []
        }});
        let notification = event(&bare);
        assert_eq!(
            notification.payload,
            Payload {
                event_id: Some("$e".into()),
                ..Payload::default()
            }
        );
        assert_eq!(notification.json, br#"{"event_id":"$e","unread":0}"#);
        assert!(notification.devices.is_empty());
    }

    /// A server sends a notification without an event when only the counts change:
    /// nothing goes to a device for it.
    #[test]
    fn a_count_only_notify_is_dropped() {
        for json in [
            serde_json::json!({"notification": {
                "counts": {"unread": 4}, "devices": [device("KEY")]
            }}),
            serde_json::json!({"notification": {
                "room_id": "!r:example.org", "event_id": null,
                "counts": {"unread": 0, "missed_calls": 1}, "prio": "low",
                "devices": [device("KEY")]
            }}),
        ] {
            assert!(matches!(parse_json(&json), Ok(Notify::CountOnly)), "{json}");
        }
    }

    #[test]
    fn a_notify_that_is_not_one_is_refused() {
        let not_json: [&[u8]; 4] = [
            b"",
            b"{",
            b"notification",
            b"{\"notification\": {\"devices\": []}} trailing",
        ];
        for body in not_json {
            assert_eq!(parse(body).unwrap_err(), Refused::NotJson, "{body:?}");
        }
        let many: Vec<_> = (0..=MAX_DEVICES)
            .map(|i| device(&format!("K{i}")))
            .collect();
        let long_id = format!("${}", "a".repeat(MAX_ID));
        for (json, why) in [
            (serde_json::json!([]), Refused::Shape),
            (serde_json::json!({}), Refused::Shape),
            (serde_json::json!({"notification": {}}), Refused::Shape),
            (
                serde_json::json!({"notification": {"event_id": "$e", "devices": {}}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": 5, "devices": []}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "prio": "urgent", "devices": []}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "counts": {"unread": -1}, "devices": []}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "devices": [{"pushkey": "K"}]}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "devices": [{"app_id": "a", "pushkey": 1}]}}),
                Refused::Shape,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "devices": many}}),
                Refused::TooManyDevices,
            ),
            (
                serde_json::json!({"notification": {"event_id": "e", "devices": []}}),
                Refused::BadId,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$", "devices": []}}),
                Refused::BadId,
            ),
            (
                serde_json::json!({"notification": {"event_id": long_id, "devices": []}}),
                Refused::BadId,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "room_id": "#alias:x", "devices": []}}),
                Refused::BadId,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e", "room_id": "!r\u{1b}[31m:x", "devices": []}}),
                Refused::BadId,
            ),
            (
                serde_json::json!({"notification": {"event_id": "$e\u{202e}", "devices": []}}),
                Refused::BadId,
            ),
        ] {
            assert_eq!(parse_json(&json).unwrap_err(), why, "{json}");
        }
        // A key named twice is not taken either.
        let twice = br#"{"notification": {"event_id": "$a", "event_id": "$b", "devices": []}}"#;
        assert_eq!(parse(twice).unwrap_err(), Refused::Shape);
        // As many devices as allowed are fine.
        let most: Vec<_> = (0..MAX_DEVICES).map(|i| device(&format!("K{i}"))).collect();
        let json = serde_json::json!({"notification": {"event_id": "$e", "devices": most}});
        assert_eq!(event(&json).devices.len(), MAX_DEVICES);
    }

    /// Names are made safe and short, and the payload stays under its limit whatever
    /// the server sends, also with ids at their longest and names of nothing but
    /// marks that take no room.
    #[test]
    fn names_are_cleaned_and_cut_and_the_payload_stays_small() {
        let with = |room_name: &str, sender: &str| {
            let mut json = tuwunel_notify(serde_json::json!([]));
            json["notification"]["room_name"] = room_name.into();
            json["notification"]["sender_display_name"] = sender.into();
            event(&json).payload
        };
        let payload = with("Two\nlines\u{1b}[31m", "  Ann\u{202e}  ");
        assert_eq!(payload.room_name.as_deref(), Some("Two lines[31m"));
        assert_eq!(payload.sender_display_name.as_deref(), Some("Ann"));
        // Nothing to show: no name.
        let payload = with("   ", "\u{200b}\u{200b}");
        assert_eq!(payload.room_name, None);
        assert_eq!(payload.sender_display_name, None);
        // Long names are cut to their columns ...
        let payload = with(&"r".repeat(500), &"界".repeat(500));
        let room = payload.room_name.unwrap();
        assert_eq!(text::width(&room), NAME_COLUMNS, "{room}");
        assert!(room.ends_with('…'));
        assert!(text::width(&payload.sender_display_name.unwrap()) <= NAME_COLUMNS);
        // ... and to their bytes.
        let marks = format!("a{}", "\u{301}".repeat(5000));
        let payload = with(&marks, &format!("{}b", "e\u{301}".repeat(400)));
        for name in [
            payload.room_name.unwrap(),
            payload.sender_display_name.unwrap(),
        ] {
            assert!(name.len() <= NAME_BYTES, "{}", name.len());
        }

        // The longest ids and names, all of characters that JSON escapes: still small.
        let mut json = tuwunel_notify(serde_json::json!([]));
        json["notification"]["event_id"] = format!("${}", "\"".repeat(MAX_ID - 1)).into();
        json["notification"]["room_id"] = format!("!{}", "\\".repeat(MAX_ID - 1)).into();
        json["notification"]["room_name"] = "\"".repeat(10_000).into();
        json["notification"]["sender_display_name"] = "\\".repeat(10_000).into();
        json["notification"]["counts"]["unread"] = u64::MAX.into();
        let notification = event(&json);
        assert!(
            notification.json.len() <= MAX_PAYLOAD,
            "{}",
            notification.json.len()
        );
        let back: Payload = serde_json::from_slice(&notification.json).unwrap();
        assert_eq!(back.unread, u64::MAX);
        assert!(back.room_name.is_some() && back.event_id.is_some());
    }

    /// When even bounded fields would not fit, the names go first, then the ids.
    #[test]
    fn a_payload_that_would_not_fit_loses_its_names_first() {
        let mut payload = Payload {
            room_id: Some("!r".into()),
            event_id: Some("$e".into()),
            room_name: Some("n".repeat(MAX_PAYLOAD)),
            sender_display_name: Some("s".into()),
            unread: 1,
        };
        let json = small_json(&mut payload);
        assert_eq!(json, br#"{"room_id":"!r","event_id":"$e","unread":1}"#);
        let mut payload = Payload {
            room_id: Some("!".repeat(MAX_PAYLOAD)),
            event_id: Some("$e".into()),
            unread: 1,
            ..Payload::default()
        };
        assert_eq!(small_json(&mut payload), br#"{"unread":1}"#);
    }

    #[test]
    fn the_debug_output_of_a_notification_holds_nothing_private() {
        let notification = event(&tuwunel_notify(serde_json::json!([device(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6"
        )])));
        let shown = format!("{notification:?} {:?}", notification.devices);
        for private in [
            "slw48", "3957", "Major", "Mission", "BCVxsr7N", "fcm", "BTBZ", "example",
        ] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("devices: 1"), "{shown}");
    }
}
