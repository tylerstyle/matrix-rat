//! What an event says of others: the thread it is in and the message it answers, and what the
//! server sent along with it, which is its newest edit and a summary of its thread.

use std::sync::Arc;

use matrix_sdk::deserialized_responses::{
    EncryptionInfo, UnsignedDecryptionResult, UnsignedEventLocation,
};
use matrix_sdk::ruma::events::poll::unstable_start::{
    SyncUnstablePollStartEvent, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::room::message::{
    Relation, RelationWithoutReplacement, SyncRoomMessageEvent,
};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, BundledMessageLikeRelations,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId};

use super::items::{AggThreadSummary, EditKind, StoredEdit};

pub(super) fn extract_thread_root(
    relates_to: Option<&RelationWithoutReplacement>,
) -> Option<OwnedEventId> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma RelationWithoutReplacement"
    )]
    match relates_to? {
        RelationWithoutReplacement::Thread(thread) => Some(thread.event_id.clone()),
        _ => None,
    }
}

pub(super) fn extract_bundled_thread_summary(
    raw: &Raw<AnySyncTimelineEvent>,
) -> Option<AggThreadSummary> {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        #[serde(rename = "m.relations")]
        relations: Option<Relations>,
    }
    #[derive(serde::Deserialize)]
    struct Relations {
        #[serde(rename = "m.thread")]
        thread: Option<BundledThread>,
    }
    #[derive(serde::Deserialize)]
    struct BundledThread {
        #[serde(default)]
        count: u32,
        latest_event: Option<LatestEvent>,
    }
    #[derive(serde::Deserialize)]
    struct LatestEvent {
        sender: Option<OwnedUserId>,
        content: Option<LatestContent>,
    }
    #[derive(serde::Deserialize)]
    struct LatestContent {
        body: Option<String>,
    }
    let bundled = raw
        .get_field::<Unsigned>("unsigned")
        .ok()
        .flatten()?
        .relations?
        .thread?;
    if bundled.count == 0 {
        return None;
    }
    let (latest_sender, latest_body) = match bundled.latest_event {
        Some(ev) => (ev.sender, ev.content.and_then(|c| c.body)),
        None => (None, None),
    };
    Some(AggThreadSummary {
        replies: bundled.count,
        latest_sender,
        latest_body,
    })
}

pub(super) fn extract_in_reply_to(
    relates_to: Option<RelationWithoutReplacement>,
) -> Option<OwnedEventId> {
    match relates_to? {
        RelationWithoutReplacement::Reply(reply) => Some(reply.in_reply_to.event_id),
        // In a non-thread-focused live timeline (`is_thread_focus == false`), `Timeline`
        // keeps `thread.in_reply_to` even when `is_falling_back` is true.
        RelationWithoutReplacement::Thread(thread) => {
            thread.in_reply_to.map(|reply| reply.event_id)
        }
        _ => None,
    }
}

/// The edit that the server sent along with an event, if it did.
pub(in crate::matrix) fn extract_bundled_edit_json(
    raw: &Raw<AnySyncTimelineEvent>,
) -> Option<Raw<AnySyncTimelineEvent>> {
    let unsigned: Raw<serde_json::Value> = raw.get_field("unsigned").ok()??;
    let relations: Raw<serde_json::Value> = unsigned.get_field("m.relations").ok()??;
    relations
        .get_field::<Raw<AnySyncTimelineEvent>>("m.replace")
        .ok()?
}

/// How that edit was encrypted; `None` if it came in the clear or cannot be read.
pub(in crate::matrix) fn bundled_edit_encryption_info(
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<Arc<EncryptionInfo>> {
    match unsigned_enc?.get(&UnsignedEventLocation::RelationsReplace)? {
        UnsignedDecryptionResult::Decrypted(info) => Some(info.clone()),
        UnsignedDecryptionResult::UnableToDecrypt(_) => None,
    }
}

pub(super) fn extract_bundled_room_edit(
    relations: BundledMessageLikeRelations<AnySyncMessageLikeEvent>,
    raw: &Raw<AnySyncTimelineEvent>,
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<StoredEdit> {
    let edit_raw = extract_bundled_edit_json(raw)?;
    let AnySyncMessageLikeEvent::RoomMessage(SyncRoomMessageEvent::Original(ev)) =
        *relations.replace?
    else {
        return None;
    };
    let Some(Relation::Replacement(re)) = ev.content.relates_to else {
        return None;
    };
    Some(StoredEdit {
        event_id: ev.event_id,
        timestamp: ev.origin_server_ts,
        kind: EditKind::RoomMessage(re.new_content),
        raw: edit_raw,
        encryption_info: bundled_edit_encryption_info(unsigned_enc),
    })
}

pub(super) fn extract_bundled_poll_edit(
    relations: BundledMessageLikeRelations<AnySyncMessageLikeEvent>,
    raw: &Raw<AnySyncTimelineEvent>,
    unsigned_enc: Option<
        &std::collections::BTreeMap<UnsignedEventLocation, UnsignedDecryptionResult>,
    >,
) -> Option<StoredEdit> {
    let edit_raw = extract_bundled_edit_json(raw)?;
    let AnySyncMessageLikeEvent::UnstablePollStart(SyncUnstablePollStartEvent::Original(ev)) =
        *relations.replace?
    else {
        return None;
    };
    let UnstablePollStartEventContent::Replacement(re) = ev.content else {
        return None;
    };
    Some(StoredEdit {
        event_id: ev.event_id,
        timestamp: ev.origin_server_ts,
        kind: EditKind::Poll(re.relates_to.new_content),
        raw: edit_raw,
        encryption_info: bundled_edit_encryption_info(unsigned_enc),
    })
}
