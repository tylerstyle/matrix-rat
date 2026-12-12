//! Notifications for the browser app while it is closed (Web Push): what the browser
//! app and the push gateway agree on.
//!
//! The browser app subscribes with its browser's push service and registers a pusher on
//! the user's homeserver; the homeserver hands each notification to the gateway
//! (`matrix-rat push-gateway`, [`gateway`]), which encrypts a small part of it for that
//! browser alone and hands it to the push service. The pusher follows Sygnal's webpush
//! convention, so that other gateways could serve it too:
//!
//! - kind `http`, app id [`APP_ID`];
//! - pushkey: the subscription's `p256dh` key (base64url, 65 bytes uncompressed);
//! - data: `url`, the gateway's [`NOTIFY_PATH`] at the server, and [`WebPushData`]:
//!   the push service's `endpoint` and the subscription's `auth` secret (base64url).
//!
//! A server that runs the gateway says so in its `/.well-known/matrix/client` under
//! [`WELL_KNOWN_KEY`]: `{"url": "https://…/_matrix/push/v1/notify",
//! "vapid_public_key": "<base64url>"}`. What reaches the browser is a [`Payload`]: who
//! wrote in which room, never what.

// The browser's half (the setting, the pusher, the service worker) uses these; until it
// does, only the gateway does, which the browser build leaves out.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(not(target_family = "wasm"))]
pub mod gateway;

/// The app id of the browser app's pushers. The gateway serves no other.
pub const APP_ID: &str = "de.tergelius.matrix_rat.web";

/// The key in the server's `/.well-known/matrix/client` that announces a gateway.
pub const WELL_KNOWN_KEY: &str = "de.tergelius.matrix_rat.push";

/// Where a push gateway takes notifications (the Push Gateway API, v1).
pub const NOTIFY_PATH: &str = "/_matrix/push/v1/notify";

/// The largest [`Payload`] in bytes, before it is encrypted. A push service takes 4096
/// bytes; the encryption adds 103 and the rest stays free.
pub const MAX_PAYLOAD: usize = 3072;

/// What a pusher's `data` holds besides the gateway's `url`: where the browser's push
/// service takes messages for this subscription, and its authentication secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPushData {
    /// The subscription's endpoint (an `https` URL of the push service).
    pub endpoint: String,
    /// The subscription's `auth` secret, base64url (16 bytes).
    pub auth: String,
}

/// Hand-written: the endpoint names the browser at its push service, and the secret is
/// one.
impl fmt::Debug for WebPushData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebPushData")
    }
}

/// What the gateway sends to the browser, as JSON, encrypted for it: enough to say who
/// wrote in which room and to open it, never the message. A field is left out when the
/// server did not say it. The names are cleaned of control characters and cut short.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_display_name: Option<String>,
    /// The user's unread count as the server counts it (for the app's badge).
    #[serde(default)]
    pub unread: u64,
}

/// Hand-written: ids and names are private; whether they are there is not.
impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Payload")
            .field("room_id", &self.room_id.is_some())
            .field("event_id", &self.event_id.is_some())
            .field("room_name", &self.room_name.is_some())
            .field("sender_display_name", &self.sender_display_name.is_some())
            .field("unread", &self.unread)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pusher's data and the payload as both halves read and write them; the
    /// gateway reads the data the homeserver passes on, which may hold more.
    #[test]
    fn the_pusher_data_and_the_payload_have_the_shape_both_halves_agree_on() {
        let data = WebPushData {
            endpoint: "https://fcm.googleapis.com/fcm/send/abc".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        };
        let json = serde_json::to_value(&data).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
                "auth": "BTBZMqHH6r4Tts7J_aSIgg",
            })
        );
        // What the homeserver passes on: the pusher's data, here with its format and a
        // field of another app.
        let passed_on = serde_json::json!({
            "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
            "auth": "BTBZMqHH6r4Tts7J_aSIgg",
            "format": "full",
            "org.example.other": true,
        });
        assert_eq!(
            serde_json::from_value::<WebPushData>(passed_on).unwrap(),
            data
        );

        let payload = Payload {
            room_id: Some("!room:example.org".into()),
            event_id: Some("$event".into()),
            room_name: None,
            sender_display_name: Some("Ann".into()),
            unread: 3,
        };
        assert_eq!(
            serde_json::to_string(&payload).unwrap(),
            r#"{"room_id":"!room:example.org","event_id":"$event","sender_display_name":"Ann","unread":3}"#
        );
        assert_eq!(
            serde_json::from_str::<Payload>(r#"{"unread":0}"#).unwrap(),
            Payload::default()
        );

        // Nothing of either in debug output.
        let shown = format!("{data:?} {payload:?}");
        for private in ["fcm", "abc", "BTBZ", "!room", "example", "$event", "Ann"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }
}
