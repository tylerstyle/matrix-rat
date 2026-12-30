//! Whether the warning that a message was sent by somebody else than it says is right in a bridged
//! room: the bridge's bot sends for the people on the other side. Only for the timeline on the
//! screen; what an agent reads keeps the warning.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::{AlgorithmInfo, EncryptionInfo};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;

use super::RoomBridge;
use super::cache::BridgeStates;
use crate::model::{Message, Shield};

/// Extracts the base64 Curve25519 key of the device that created the Megolm session.
fn megolm_curve25519_key(info: &EncryptionInfo) -> Option<&str> {
    match &info.algorithm_info {
        AlgorithmInfo::MegolmV1AesSha2 { curve25519_key, .. } if !curve25519_key.is_empty() => {
            Some(curve25519_key.as_str())
        }
        AlgorithmInfo::MegolmV1AesSha2 { .. } | AlgorithmInfo::OlmV1Curve25519AesSha2 { .. } => {
            None
        }
    }
}

/// Pure decision: clears [`Shield::SenderMismatch`] while the room's bridge fetch is
/// pending (to avoid flashing a false red `⚠`), or once settled when the Megolm session's
/// Curve25519 key belongs to one of the room's bridge bot devices. All other shields stay
/// untouched.
fn should_clear_sender_mismatch(
    shield: Option<Shield>,
    megolm_key: Option<&str>,
    bot_keys: &HashSet<String>,
    pending: bool,
) -> bool {
    matches!(shield, Some(Shield::SenderMismatch))
        && (pending || megolm_key.is_some_and(|key| bot_keys.contains(key)))
}

/// Clears [`Shield::SenderMismatch`] on interactive timeline `messages` while `bridge` is
/// pending or when the message's Megolm session key belongs to a non-blacklisted device of
/// one of `bridge.bots`. Bot keys are cached in `bridges` and filled strictly from the
/// local crypto store (no network requests).
///
/// Covers both ghost users and double-puppeted own messages sent via the bridge.
/// Messages encrypted by any other user/device keep [`Shield::SenderMismatch`] once
/// `bridge.pending` is `false` (including after a failed/timed-out fetch), and all other
/// shields remain unchanged.
pub(in crate::matrix) async fn clear_known_bridge_shields(
    room: &Room,
    messages: &mut [Message],
    items: &Vector<Arc<TimelineItem>>,
    bridge: &RoomBridge,
    bridges: &BridgeStates,
) {
    if !messages
        .iter()
        .any(|message| message.shield == Some(Shield::SenderMismatch))
    {
        return;
    }
    if bridge.pending {
        for message in messages {
            if message.shield == Some(Shield::SenderMismatch) {
                message.shield = None;
            }
        }
        return;
    }
    if bridge.bots.is_empty() {
        return;
    }
    let (mut bot_keys, missing, epoch) = bridges.cached_bot_keys(&bridge.bots);
    if !missing.is_empty() {
        let encryption = room.client().encryption();
        for bot in missing {
            let devices = match encryption.get_user_devices(&bot).await {
                Ok(devices) => devices,
                Err(err) => {
                    tracing::debug!(
                        why = %crate::logsafe::kind(&err),
                        "could not read bridge bot devices from crypto store"
                    );
                    continue;
                }
            };
            let mut keys = HashSet::new();
            for device in devices.devices() {
                if device.is_blacklisted() {
                    continue;
                }
                if let Some(key) = device.curve25519_key() {
                    keys.insert(key.to_base64());
                }
            }
            bot_keys.extend(keys.iter().cloned());
            bridges.store_bot_keys(bot, keys, epoch);
        }
    }
    if bot_keys.is_empty() {
        return;
    }
    let keys_by_id: HashMap<&str, &str> = items
        .iter()
        .filter_map(|item| {
            let info = item.as_event()?.encryption_info()?;
            let key = megolm_curve25519_key(info)?;
            Some((item.unique_id().0.as_str(), key))
        })
        .collect();
    for message in messages {
        let key = keys_by_id.get(message.id.as_str()).copied();
        if should_clear_sender_mismatch(message.shield, key, &bot_keys, false) {
            message.shield = None;
        }
    }
}

#[cfg(test)]
mod tests;
