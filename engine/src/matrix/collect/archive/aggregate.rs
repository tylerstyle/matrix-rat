//! The events of a room put together, as a chat shows them: an edit changes the message it belongs
//! to, a deletion empties it, reactions and votes are counted at theirs. The events come oldest
//! first; one that comes before what it belongs to waits for it.
//!
//! Nothing is asked of the server here. What an event brings along of others is read in
//! `bundled.rs`, what is collected of each is in `items.rs`.

use std::collections::{HashMap, HashSet};

use matrix_sdk::deserialized_responses::{TimelineEvent, TimelineEventKind};
use matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartEventContent;
use matrix_sdk::ruma::events::room::encrypted::EncryptedEventScheme;
use matrix_sdk::ruma::events::room::member::{
    MembershipChange as RumaMembershipChange, MembershipState,
};
use matrix_sdk::ruma::events::room::message::{
    MessageType, Relation, RelationWithoutReplacement, RoomMessageEventContent,
};
use matrix_sdk::ruma::events::{
    AnyMessageLikeEventContent, AnySyncMessageLikeEvent, AnySyncStateEvent, AnySyncTimelineEvent,
    MessageLikeEventType, StateEventType, SyncMessageLikeEvent, SyncStateEvent,
};
use matrix_sdk::ruma::html::{HtmlSanitizerMode, RemoveReplyFallback};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId, UInt};
use matrix_sdk_base::crypto::types::events::CryptoContextInfo;

use super::bundled::{
    extract_bundled_poll_edit, extract_bundled_room_edit, extract_bundled_thread_summary,
    extract_in_reply_to, extract_thread_root,
};
use super::items::{
    AggItem, AggKind, AggPoll, AggRefKind, Aggregated, EditKind, StoredEdit, StoredPollResponse,
    StoredReaction, TargetIndex, ValidEdits,
};
use super::messages::map_membership_change;
use super::{YIELD_CHECK_STRIDE, Yielder};
use crate::matrix::convert::{self, Because};
use crate::matrix::source;

/// A device about which nothing is known: no message counts as older than it is.
pub(super) fn unknown_device() -> CryptoContextInfo {
    CryptoContextInfo {
        device_creation_ts: MilliSecondsSinceUnixEpoch(UInt::from(0u32)),
        this_device_is_verified: true,
        backup_exists_on_server: true,
        is_backup_configured: true,
    }
}

/// Deduplicates `raw_events` by `event_id` keeping the first copy's position and preferring
/// decrypted copies over UTD copies (same rule as `without_repeats` / `EventDedup`).
async fn dedup_raw_events(
    mut events: Vec<TimelineEvent>,
    yielder: &mut Yielder,
) -> Vec<TimelineEvent> {
    use std::collections::hash_map::Entry;
    let mut first: HashMap<OwnedEventId, usize> = HashMap::with_capacity(events.len());
    let mut stays = vec![true; events.len()];
    for at in 0..events.len() {
        if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        let Some(id) = events[at].event_id().map(ToOwned::to_owned) else {
            continue;
        };
        match first.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(at);
            }
            Entry::Occupied(slot) => {
                let kept = *slot.get();
                stays[at] = false;
                if convert::takes_over(events[kept].kind.is_utd(), events[at].kind.is_utd(), true) {
                    events.swap(kept, at);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(events.len());
    for (idx, (ev, keep)) in events.into_iter().zip(stays).enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if keep {
            out.push(ev);
        }
    }
    out
}

fn default_edit_valid(orig: &AggItem, edit: &StoredEdit) -> bool {
    source::valid_edit(
        &orig.raw,
        orig.encryption_info.as_deref(),
        &edit.raw,
        edit.encryption_info.as_deref(),
    )
}

/// Aggregates chronological (oldest-first) `raw_events` into timeline items, applying edits
/// (validated once per edit via `source::valid_edit`), redactions (of
/// messages, edits, reactions, and poll responses), reactions (deduped per `(sender, key)`),
/// thread summaries, and polls.
pub(super) async fn aggregate_events(
    raw_events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    yielder: &mut Yielder,
) -> Aggregated {
    aggregate_events_with(raw_events, rules, yielder, default_edit_valid).await
}

async fn aggregate_events_with(
    raw_events: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    yielder: &mut Yielder,
    mut validate_edit: impl FnMut(&AggItem, &StoredEdit) -> bool,
) -> Aggregated {
    let raw_events = dedup_raw_events(raw_events, yielder).await;

    let mut items: Vec<AggItem> = Vec::with_capacity(raw_events.len());
    let mut index_by_id: HashMap<OwnedEventId, usize> = HashMap::with_capacity(raw_events.len());
    // Pending edits whose target event has not arrived yet, keyed by edit event ID for
    // O(1) redaction; validated once when target arrives.
    let mut pending_edits: HashMap<OwnedEventId, TargetIndex<(usize, StoredEdit)>> = HashMap::new();
    // Already-validated standalone edits whose target event is in `items`, indexed by
    // chronological sequence and event ID.
    let mut valid_edits: HashMap<OwnedEventId, ValidEdits> = HashMap::new();
    // Already-validated bundled edit per target event.
    let mut valid_bundled_edits: HashMap<OwnedEventId, StoredEdit> = HashMap::new();
    // Active reaction events keyed by target event ID -> reaction event ID for O(1) redaction.
    let mut reactions_by_target: HashMap<OwnedEventId, TargetIndex<StoredReaction>> =
        HashMap::new();
    // Reference count of active reaction events per `(target_id, key, sender)` so removing
    // one duplicate reaction never scans the target's other reactions.
    let mut reaction_counts: HashMap<(OwnedEventId, String, OwnedUserId), usize> = HashMap::new();
    let mut agg_target: HashMap<OwnedEventId, (OwnedEventId, AggRefKind)> = HashMap::new();
    let mut redacted_ids: HashSet<OwnedEventId> = HashSet::new();
    let mut redacted_because: HashMap<OwnedEventId, Because> = HashMap::new();
    let mut pending_poll_responses: HashMap<OwnedEventId, TargetIndex<StoredPollResponse>> =
        HashMap::new();
    let mut pending_poll_ends: HashMap<OwnedEventId, MilliSecondsSinceUnixEpoch> = HashMap::new();
    let mut pending_threads: HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>> =
        HashMap::new();
    #[cfg(test)]
    let mut retired_lookup_steps = 0usize;

    for (step, ev) in raw_events.into_iter().enumerate() {
        if step > 0 && step.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }

        let utd = match &ev.kind {
            TimelineEventKind::UnableToDecrypt { utd_info, .. } => Some(utd_info.clone()),
            TimelineEventKind::Decrypted(_) | TimelineEventKind::PlainText { .. } => None,
        };
        let encryption_info = ev.kind.encryption_info().cloned();
        let unsigned_enc = match &ev.kind {
            TimelineEventKind::Decrypted(d) => d.unsigned_encryption_info.clone(),
            TimelineEventKind::UnableToDecrypt { .. } | TimelineEventKind::PlainText { .. } => None,
        };
        let raw = ev.kind.raw().clone();

        let parsed = match raw.deserialize() {
            Ok(event) => event,
            Err(_) => {
                // Failed-to-parse events become a fallback timeline item, matching Timeline.
                if let (Some(event_id), Some(sender), Some(timestamp)) = (
                    ev.event_id().map(ToOwned::to_owned),
                    ev.kind.parse_sender(),
                    raw.get_field::<MilliSecondsSinceUnixEpoch>("origin_server_ts")
                        .ok()
                        .flatten()
                        .or(ev.timestamp),
                ) {
                    let idx = items.len();
                    index_by_id.insert(event_id.clone(), idx);
                    items.push(AggItem::new(
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        AggKind::UnreadableEvent,
                    ));
                }
                continue;
            }
        };

        let event_id = parsed.event_id().to_owned();
        let sender = parsed.sender().to_owned();
        let timestamp = parsed.origin_server_ts();

        if let Some(info) = utd {
            // Matching matrix-sdk-ui: UTD items keep `in_reply_to: None` even if cleartext
            // `m.relates_to` is present on the outer encrypted envelope.
            let idx = items.len();
            index_by_id.insert(event_id.clone(), idx);
            let mut item = AggItem::new(
                event_id.clone(),
                sender,
                timestamp,
                raw,
                encryption_info,
                AggKind::UnableToDecrypt(in_a_rooms_way(&parsed).then(|| Box::new(info))),
            );
            if redacted_ids.contains(&event_id) {
                item.redact(redacted_because.get(&event_id).cloned().unwrap_or_default());
            } else if let Some(rxns) = reactions_by_target.get(&event_id) {
                let mut ordered: Vec<&StoredReaction> = rxns.values().collect();
                ordered.sort_unstable_by_key(|r| r.seq);
                for r in ordered {
                    item.add_reaction(&r.key, &r.sender);
                }
            }
            items.push(item);
            continue;
        }

        match parsed {
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomRedaction(red)) => {
                if let Some(target_id) = red.redacts(&rules.redaction).map(ToOwned::to_owned) {
                    let because = Because {
                        by: Some(sender),
                        reason: red.as_original().and_then(|red| red.content.reason.clone()),
                    };
                    redacted_ids.insert(target_id.clone());
                    redacted_because
                        .entry(target_id.clone())
                        .or_insert_with(|| because.clone());
                    if let Some((parent_id, ref_kind)) = agg_target.remove(&target_id) {
                        match ref_kind {
                            AggRefKind::Reaction => {
                                let removed_rxn = reactions_by_target
                                    .get_mut(&parent_id)
                                    .and_then(|map| map.remove(&target_id));
                                if let Some(rxn) = removed_rxn {
                                    let count_key =
                                        (parent_id.clone(), rxn.key.clone(), rxn.sender.clone());
                                    let remaining = match reaction_counts.get_mut(&count_key) {
                                        Some(c) if *c > 1 => {
                                            *c -= 1;
                                            *c
                                        }
                                        Some(_) => {
                                            reaction_counts.remove(&count_key);
                                            0
                                        }
                                        None => 0,
                                    };
                                    if remaining == 0
                                        && let Some(&parent_idx) = index_by_id.get(&parent_id)
                                    {
                                        items[parent_idx].remove_reaction(&rxn.key, &rxn.sender);
                                    }
                                }
                            }
                            AggRefKind::Edit => {
                                if let Some(pending) = pending_edits.get_mut(&parent_id) {
                                    pending.remove(&target_id);
                                }
                                let prev_latest_id = valid_edits
                                    .get(&parent_id)
                                    .and_then(ValidEdits::latest)
                                    .map(|e| e.event_id.clone());
                                let removed_valid = valid_edits
                                    .get_mut(&parent_id)
                                    .is_some_and(|e| e.remove_by_id(&target_id));
                                let removed_bundled = valid_bundled_edits
                                    .get(&parent_id)
                                    .is_some_and(|b| b.event_id == target_id);
                                if removed_bundled {
                                    valid_bundled_edits.remove(&parent_id);
                                }
                                let winner_changed = removed_bundled
                                    || (removed_valid
                                        && prev_latest_id.as_ref() == Some(&target_id));
                                if winner_changed
                                    && let Some(&parent_idx) = index_by_id.get(&parent_id)
                                {
                                    apply_winning_edit(
                                        &mut items[parent_idx],
                                        valid_edits.get(&parent_id).and_then(ValidEdits::latest),
                                        valid_bundled_edits.get(&parent_id),
                                    );
                                }
                            }
                            AggRefKind::PollResponse => {
                                if let Some(pending) = pending_poll_responses.get_mut(&parent_id) {
                                    pending.remove(&target_id);
                                }
                                if let Some(&parent_idx) = index_by_id.get(&parent_id)
                                    && let AggKind::Poll(poll) = &mut items[parent_idx].kind
                                {
                                    poll.responses.remove(&target_id);
                                }
                            }
                        }
                    } else if let Some(&idx) = index_by_id.get(&target_id) {
                        items[idx].redact(because);
                    }
                } else {
                    // Redacted redaction event: shown as redacted, matching default_event_filter.
                    let because = convert::redacted_because(&raw);
                    let idx = items.len();
                    index_by_id.insert(event_id.clone(), idx);
                    let mut item = AggItem::new(
                        event_id,
                        sender,
                        timestamp,
                        raw,
                        encryption_info,
                        AggKind::Redacted,
                    );
                    item.because = because;
                    items.push(item);
                }
            }

            AnySyncTimelineEvent::MessageLike(msg_ev) => {
                let relations = msg_ev.relations();
                let event_type = msg_ev.event_type();
                let Some(content) = msg_ev.original_content() else {
                    // Already redacted on the server: hide redacted reactions, show everything else.
                    if event_type != MessageLikeEventType::Reaction {
                        let because = convert::redacted_because(&raw);
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id,
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Redacted,
                        );
                        item.because = because;
                        items.push(item);
                    }
                    continue;
                };

                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "foreign ruma AnyMessageLikeEventContent and MessageType"
                )]
                match content {
                    AnyMessageLikeEventContent::Reaction(c) => {
                        let target_id = c.relates_to.event_id;
                        let key = c.relates_to.key;
                        if !redacted_ids.contains(&event_id) {
                            agg_target.insert(
                                event_id.clone(),
                                (target_id.clone(), AggRefKind::Reaction),
                            );
                            let inserted = reactions_by_target
                                .entry(target_id.clone())
                                .or_default()
                                .insert(
                                    event_id,
                                    StoredReaction {
                                        seq: step,
                                        key: key.clone(),
                                        sender: sender.clone(),
                                    },
                                )
                                .is_none();
                            if inserted {
                                *reaction_counts
                                    .entry((target_id.clone(), key.clone(), sender.clone()))
                                    .or_insert(0) += 1;
                            }
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                items[idx].add_reaction(&key, &sender);
                            }
                        }
                    }

                    AnyMessageLikeEventContent::RoomMessage(RoomMessageEventContent {
                        relates_to: Some(Relation::Replacement(re)),
                        ..
                    }) => {
                        let target_id = re.event_id;
                        if !redacted_ids.contains(&event_id) {
                            let stored = StoredEdit {
                                event_id: event_id.clone(),
                                timestamp,
                                kind: EditKind::RoomMessage(re.new_content),
                                raw,
                                encryption_info,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if !matches!(items[idx].kind, AggKind::Redacted)
                                    && validate_edit(&items[idx], &stored)
                                {
                                    agg_target
                                        .insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                    let entry = valid_edits.entry(target_id.clone()).or_default();
                                    entry.insert(step, stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.latest(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(
                                    event_id.clone(),
                                    (target_id.clone(), AggRefKind::Edit),
                                );
                                pending_edits
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, (step, stored));
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::Replacement(re),
                    ) => {
                        let target_id = re.relates_to.event_id;
                        if !redacted_ids.contains(&event_id) {
                            let stored = StoredEdit {
                                event_id: event_id.clone(),
                                timestamp,
                                kind: EditKind::Poll(re.relates_to.new_content),
                                raw,
                                encryption_info,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if !matches!(items[idx].kind, AggKind::Redacted)
                                    && validate_edit(&items[idx], &stored)
                                {
                                    agg_target
                                        .insert(event_id, (target_id.clone(), AggRefKind::Edit));
                                    let entry = valid_edits.entry(target_id.clone()).or_default();
                                    entry.insert(step, stored);
                                    apply_winning_edit(
                                        &mut items[idx],
                                        entry.latest(),
                                        valid_bundled_edits.get(&target_id),
                                    );
                                }
                            } else {
                                agg_target.insert(
                                    event_id.clone(),
                                    (target_id.clone(), AggRefKind::Edit),
                                );
                                pending_edits
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, (step, stored));
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollResponse(c) => {
                        let target_id = c.relates_to.event_id;
                        if !redacted_ids.contains(&event_id) {
                            agg_target.insert(
                                event_id.clone(),
                                (target_id.clone(), AggRefKind::PollResponse),
                            );
                            let resp = StoredPollResponse {
                                seq: step,
                                sender,
                                timestamp,
                                answers: c.poll_response.answers,
                            };
                            if let Some(&idx) = index_by_id.get(&target_id) {
                                if let AggKind::Poll(poll) = &mut items[idx].kind {
                                    poll.responses.insert(event_id, resp);
                                }
                            } else {
                                pending_poll_responses
                                    .entry(target_id)
                                    .or_default()
                                    .insert(event_id, resp);
                            }
                        }
                    }

                    AnyMessageLikeEventContent::UnstablePollEnd(c) => {
                        let target_id = c.relates_to.event_id;
                        if let Some(&idx) = index_by_id.get(&target_id) {
                            if let AggKind::Poll(poll) = &mut items[idx].kind
                                && poll.end_time.is_none()
                            {
                                poll.end_time = Some(timestamp);
                            }
                        } else {
                            pending_poll_ends.entry(target_id).or_insert(timestamp);
                        }
                    }

                    AnyMessageLikeEventContent::Beacon(_)
                    | AnyMessageLikeEventContent::RtcDecline(_) => {}

                    AnyMessageLikeEventContent::RoomMessage(mut msg) => {
                        if !matches!(
                            msg.msgtype,
                            MessageType::Audio(_)
                                | MessageType::Emote(_)
                                | MessageType::File(_)
                                | MessageType::Image(_)
                                | MessageType::Location(_)
                                | MessageType::Notice(_)
                                | MessageType::ServerNotice(_)
                                | MessageType::Text(_)
                                | MessageType::Video(_)
                                | MessageType::VerificationRequest(_)
                        ) {
                            continue;
                        }
                        let rel: Option<RelationWithoutReplacement> =
                            msg.relates_to.clone().and_then(|r| r.try_into().ok());
                        let thread_root = extract_thread_root(rel.as_ref());
                        let in_reply_to = extract_in_reply_to(rel);
                        let remove_fallback = if in_reply_to.is_some() {
                            RemoveReplyFallback::Yes
                        } else {
                            RemoveReplyFallback::No
                        };
                        msg.msgtype
                            .sanitize(HtmlSanitizerMode::Compat, remove_fallback);

                        if let Some(root_id) = thread_root {
                            let reply_body = Some(msg.msgtype.body().to_owned());
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), reply_body);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), reply_body));
                            }
                        }

                        let bundled =
                            extract_bundled_room_edit(relations, &raw, unsigned_enc.as_ref());
                        let bundled_thread = extract_bundled_thread_summary(&raw);

                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Message {
                                msgtype: msg.msgtype,
                                mentions: msg.mentions,
                            },
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            bundled,
                            &redacted_ids,
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::Sticker(sticker) => {
                        let rel: Option<RelationWithoutReplacement> =
                            sticker.relates_to.clone().and_then(|r| r.try_into().ok());
                        if let Some(root_id) = extract_thread_root(rel.as_ref()) {
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), None);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), None));
                            }
                        }
                        let in_reply_to = extract_in_reply_to(rel);
                        let bundled_thread = extract_bundled_thread_summary(&raw);
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Sticker(Box::new(sticker)),
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            None,
                            &redacted_ids,
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::UnstablePollStart(
                        UnstablePollStartEventContent::New(c),
                    ) => {
                        if let Some(root_id) = extract_thread_root(c.relates_to.as_ref()) {
                            if let Some(&root_idx) = index_by_id.get(&root_id) {
                                items[root_idx].record_thread_reply(sender.clone(), None);
                            } else {
                                pending_threads
                                    .entry(root_id)
                                    .or_default()
                                    .push((sender.clone(), None));
                            }
                        }
                        let in_reply_to = extract_in_reply_to(c.relates_to);
                        let bundled =
                            extract_bundled_poll_edit(relations, &raw, unsigned_enc.as_ref());
                        let bundled_thread = extract_bundled_thread_summary(&raw);
                        let mut poll = AggPoll::new(c.poll_start, c.text);
                        if let Some(resps) = pending_poll_responses.remove(&event_id) {
                            poll.responses.extend_from(resps);
                        }
                        if let Some(end_ts) = pending_poll_ends.remove(&event_id) {
                            poll.end_time = Some(end_ts);
                        }
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Poll(Box::new(poll)),
                        );
                        item.in_reply_to = in_reply_to;
                        item.thread_summary = bundled_thread;
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            bundled,
                            &redacted_ids,
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::CallInvite(_)
                    | AnyMessageLikeEventContent::RtcNotification(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::Call,
                        );
                        if redacted_ids.contains(&event_id) {
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
                        }
                        items.push(item);
                    }

                    AnyMessageLikeEventContent::RoomEncrypted(_) => {
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            AggKind::UnsupportedMessage,
                        );
                        apply_pending_on_insert(
                            &mut item,
                            &event_id,
                            None,
                            &redacted_ids,
                            &redacted_because,
                            &reactions_by_target,
                            &mut pending_edits,
                            &mut valid_edits,
                            &mut valid_bundled_edits,
                            &mut agg_target,
                            &mut pending_threads,
                            &mut validate_edit,
                            #[cfg(test)]
                            &mut retired_lookup_steps,
                            yielder,
                        )
                        .await;
                        items.push(item);
                    }

                    // All other message-like events are filtered out by default_event_filter.
                    _ => {}
                }
            }

            AnySyncTimelineEvent::State(state_ev) =>
            {
                #[expect(
                    clippy::wildcard_enum_match_arm,
                    reason = "foreign ruma AnySyncStateEvent"
                )]
                match state_ev {
                    AnySyncStateEvent::RoomMember(member_ev) => {
                        let kind = match member_ev {
                            SyncStateEvent::Original(ev) => {
                                let change = ev.membership_change();
                                if matches!(change, RumaMembershipChange::ProfileChanged { .. }) {
                                    AggKind::ProfileChange
                                } else {
                                    let mapped = map_membership_change(&change);
                                    let is_invite =
                                        ev.content.membership == MembershipState::Invite;
                                    let display_name = ev.content.displayname.or_else(|| {
                                        ev.unsigned.prev_content.and_then(|prev| prev.displayname)
                                    });
                                    AggKind::MembershipChange {
                                        user_id: ev.state_key,
                                        display_name,
                                        change: Some(mapped),
                                        is_invite,
                                    }
                                }
                            }
                            SyncStateEvent::Redacted(ev) => AggKind::deleted_change(ev.state_key),
                        };
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                        );
                        if redacted_ids.contains(&event_id) {
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
                        }
                        items.push(item);
                    }

                    AnySyncStateEvent::BeaconInfo(beacon_ev) => {
                        let because = match &beacon_ev {
                            SyncStateEvent::Redacted(_) => convert::redacted_because(&raw),
                            SyncStateEvent::Original(_) => Because::default(),
                        };
                        let kind = match beacon_ev {
                            SyncStateEvent::Original(ev) if ev.content.live => {
                                AggKind::UnsupportedMessage
                            }
                            SyncStateEvent::Original(_) => continue,
                            SyncStateEvent::Redacted(_) => AggKind::Redacted,
                        };
                        let idx = items.len();
                        index_by_id.insert(event_id.clone(), idx);
                        let mut item = AggItem::new(
                            event_id.clone(),
                            sender,
                            timestamp,
                            raw,
                            encryption_info,
                            kind,
                        );
                        item.because = because;
                        if redacted_ids.contains(&event_id) {
                            item.redact(
                                redacted_because.get(&event_id).cloned().unwrap_or_default(),
                            );
                        }
                        items.push(item);
                    }

                    other => {
                        let what = other.event_type();
                        if matches!(
                            what,
                            StateEventType::RoomName
                                | StateEventType::RoomTopic
                                | StateEventType::RoomAvatar
                                | StateEventType::RoomEncryption
                                | StateEventType::RoomCreate
                        ) {
                            let continues = matches!(
                                &other,
                                AnySyncStateEvent::RoomCreate(SyncStateEvent::Original(created))
                                    if convert::leads_back(&created.content)
                            );
                            let idx = items.len();
                            index_by_id.insert(event_id.clone(), idx);
                            let mut item = AggItem::new(
                                event_id.clone(),
                                sender,
                                timestamp,
                                raw,
                                encryption_info,
                                AggKind::OtherState { what, continues },
                            );
                            if redacted_ids.contains(&event_id) {
                                item.redact(
                                    redacted_because.get(&event_id).cloned().unwrap_or_default(),
                                );
                            }
                            items.push(item);
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    let lookup_steps = retired_lookup_steps
        + items
            .iter()
            .map(|i| i.reactions.lookup_steps)
            .sum::<usize>()
        + items
            .iter()
            .filter_map(|i| match &i.kind {
                AggKind::Poll(p) => Some(p.responses.lookup_steps),
                _ => None,
            })
            .sum::<usize>()
        + valid_edits.values().map(|v| v.lookup_steps).sum::<usize>()
        + reactions_by_target
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>()
        + pending_edits
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>()
        + pending_poll_responses
            .values()
            .map(|v| v.lookup_steps)
            .sum::<usize>();

    Aggregated {
        items,
        index_by_id,
        device: unknown_device(),
        #[cfg(test)]
        lookup_steps,
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_pending_on_insert(
    item: &mut AggItem,
    event_id: &OwnedEventId,
    bundled: Option<StoredEdit>,
    redacted_ids: &HashSet<OwnedEventId>,
    redacted_because: &HashMap<OwnedEventId, Because>,
    reactions_by_target: &HashMap<OwnedEventId, TargetIndex<StoredReaction>>,
    pending_edits: &mut HashMap<OwnedEventId, TargetIndex<(usize, StoredEdit)>>,
    valid_edits: &mut HashMap<OwnedEventId, ValidEdits>,
    valid_bundled_edits: &mut HashMap<OwnedEventId, StoredEdit>,
    agg_target: &mut HashMap<OwnedEventId, (OwnedEventId, AggRefKind)>,
    pending_threads: &mut HashMap<OwnedEventId, Vec<(OwnedUserId, Option<String>)>>,
    validate_edit: &mut impl FnMut(&AggItem, &StoredEdit) -> bool,
    #[cfg(test)] retired_lookup_steps: &mut usize,
    yielder: &mut Yielder,
) {
    if let Some(replies) = pending_threads.remove(event_id) {
        for (replier, body) in replies {
            item.record_thread_reply(replier, body);
        }
    }
    if redacted_ids.contains(event_id) {
        if let Some(pending) = pending_edits.remove(event_id) {
            #[cfg(test)]
            {
                *retired_lookup_steps += pending.lookup_steps;
            }
            let _ = pending;
        }
        item.redact(redacted_because.get(event_id).cloned().unwrap_or_default());
        return;
    }
    if let Some(rxns) = reactions_by_target.get(event_id) {
        let mut ordered: Vec<&StoredReaction> = rxns.values().collect();
        ordered.sort_unstable_by_key(|r| r.seq);
        for r in ordered {
            item.add_reaction(&r.key, &r.sender);
        }
    }
    if let Some(pending) = pending_edits.remove(event_id) {
        #[cfg(test)]
        {
            *retired_lookup_steps += pending.lookup_steps;
        }
        let mut ordered: Vec<(usize, StoredEdit)> = pending.into_values().collect();
        ordered.sort_unstable_by_key(|(seq, _)| *seq);
        let mut accepted = Vec::new();
        for (i, (seq, edit)) in ordered.into_iter().enumerate() {
            if i > 0 && i.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            if !redacted_ids.contains(&edit.event_id) && validate_edit(item, &edit) {
                accepted.push((seq, edit));
            }
        }
        if !accepted.is_empty() {
            let entry = valid_edits.entry(event_id.clone()).or_default();
            for (seq, edit) in accepted {
                entry.insert(seq, edit);
            }
        }
    }
    if let Some(bundled) = bundled
        && !redacted_ids.contains(&bundled.event_id)
        && validate_edit(item, &bundled)
    {
        agg_target
            .entry(bundled.event_id.clone())
            .or_insert((event_id.clone(), AggRefKind::Edit));
        valid_bundled_edits.insert(event_id.clone(), bundled);
    }
    let best_standalone = valid_edits.get(event_id).and_then(ValidEdits::latest);
    let bundled = valid_bundled_edits.get(event_id);
    if best_standalone.is_some() || bundled.is_some() {
        apply_winning_edit(item, best_standalone, bundled);
    }
}

/// Applies the winning already-validated edit (if any) for `item` in O(1), reverting
/// cleanly to `unedited_kind` when all edits were redacted.
fn apply_winning_edit(
    item: &mut AggItem,
    best_standalone: Option<&StoredEdit>,
    valid_bundled: Option<&StoredEdit>,
) {
    if matches!(item.kind, AggKind::Redacted) {
        return;
    }

    // Restore original content before picking the winning edit so removing an edit
    // reverts cleanly while keeping any poll responses/end_time intact.
    if let Some(unedited) = item.unedited_kind.take() {
        item.kind = match (*unedited, &item.kind) {
            (AggKind::Poll(mut base), AggKind::Poll(current)) => {
                base.responses = current.responses.clone();
                base.end_time = current.end_time;
                AggKind::Poll(base)
            }
            (base, _) => base,
        };
        item.edited = false;
        item.edit_info = None;
    }

    let winner = match (best_standalone, valid_bundled) {
        (Some(s), Some(b)) => {
            if b.timestamp > s.timestamp {
                Some(b)
            } else {
                Some(s)
            }
        }
        (Some(s), None) => Some(s),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let Some(edit) = winner else {
        return;
    };

    let orig_snapshot = item.kind.clone();
    let applied = match (&edit.kind, &mut item.kind) {
        (EditKind::RoomMessage(new_content), AggKind::Message { msgtype, mentions }) => {
            let mut next = new_content.msgtype.clone();
            // Edits never carry reply fallback (matches `matrix-sdk-ui` `Message::apply_edit`).
            next.sanitize(HtmlSanitizerMode::Compat, RemoveReplyFallback::No);
            *msgtype = next;
            mentions.clone_from(&new_content.mentions);
            item.edited = true;
            true
        }
        (EditKind::Poll(new_content), AggKind::Poll(poll)) => {
            if poll.apply_edit(new_content.clone()) {
                item.edited = true;
                true
            } else {
                false
            }
        }
        _ => false,
    };
    if applied {
        item.unedited_kind = Some(Box::new(orig_snapshot));
        item.edit_info = Some(edit.encryption_info.clone());
    }
}

/// Whether `event` is encrypted the way messages in rooms are: only then the reason why it
/// cannot be read says anything.
fn in_a_rooms_way(event: &AnySyncTimelineEvent) -> bool {
    matches!(
        event,
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(
            SyncMessageLikeEvent::Original(event),
        )) if matches!(event.content.scheme, EncryptedEventScheme::MegolmV1AesSha2(_))
    )
}

#[cfg(test)]
mod tests;
