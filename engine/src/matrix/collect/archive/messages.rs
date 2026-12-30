//! The [`Message`]s that the app knows, made of what `aggregate.rs` has put together: with the names
//! that people have in the room, and without the people the user ignores. The archive and the
//! gallery take them from here.
//!
//! What a message says in words (a changed name, a new topic) is in `matrix/convert/says.rs`, as
//! for the chat.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use jiff::ZonedDateTime;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::{PollResponseData, compile_unstable_poll_results};
use matrix_sdk::ruma::events::room::member::MembershipChange as RumaMembershipChange;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::{OwnedUserId, UserId};
use matrix_sdk_base::crypto::types::events::UtdCause;
use matrix_sdk_ui::timeline::{MembershipChange, Profile, TimelineDetails};

use super::aggregate::aggregate_events;
use super::items::{AggItem, AggKind, AggPoll, Aggregated, StoredPollResponse};
use super::{YIELD_CHECK_STRIDE, Yielder};
use crate::matrix::convert::{self, Deleter, Says};
use crate::model::{ItemRef, Message, ThreadSummary};
use crate::text::{sanitize_line, truncate};

/// Loads each distinct user's current room profile once via `Profile::load` (the same
/// `room.get_member_no_sync` lookup `Timeline` uses), yielding by elapsed time on `wasm32`.
pub(super) async fn load_profiles(
    room: &Room,
    items: &[AggItem],
    yielder: &mut Yielder,
) -> HashMap<OwnedUserId, Profile> {
    let mut profiles = Profiles::default();
    load_profiles_into(room, items, &mut profiles, yielder).await;
    profiles.known
}

/// The room profiles looked up so far, by user, and the users who have none: for the
/// gallery's walk, which makes messages page by page and looks each sender up once.
#[derive(Default)]
pub(in crate::matrix::collect) struct Profiles {
    pub(super) known: HashMap<OwnedUserId, Profile>,
    unknown: HashSet<OwnedUserId>,
}

/// [`load_profiles`] into `profiles`, for the users it has not looked up yet.
pub(super) async fn load_profiles_into(
    room: &Room,
    items: &[AggItem],
    profiles: &mut Profiles,
    yielder: &mut Yielder,
) {
    let mut unique: Vec<OwnedUserId> = Vec::new();
    let mut seen: HashSet<OwnedUserId> = HashSet::new();
    let mut wanted = |user: &OwnedUserId, unique: &mut Vec<OwnedUserId>| {
        if !profiles.known.contains_key(user)
            && !profiles.unknown.contains(user)
            && seen.insert(user.clone())
        {
            unique.push(user.clone());
        }
    };
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        wanted(&item.sender, &mut unique);
        if let Some(by) = &item.because.by {
            wanted(by, &mut unique);
        }
        if let Some(latest) = item
            .thread_summary
            .as_ref()
            .and_then(|t| t.latest_sender.as_ref())
        {
            wanted(latest, &mut unique);
        }
    }
    for uid in unique {
        let before = crate::time::Instant::now();
        match Profile::load(room, &uid).await {
            Some(profile) => {
                profiles.known.insert(uid, profile);
            }
            None => {
                profiles.unknown.insert(uid);
            }
        }
        if before.elapsed() >= Duration::from_millis(1) {
            yielder.reset();
        } else {
            yielder.maybe_yield().await;
        }
    }
}

/// Aggregates chronological (oldest-first) `raw` events and converts them into the
/// messages an archive would hold: edits applied, deletions honoured, ignored people
/// left out. With `room`, senders are named by their room profiles (looked up into
/// `profiles` once each); without (tests), by their user IDs. For the gallery's walk
/// (`collect/gallery.rs`), which pages as an archive does but hands over what it finds
/// page by page.
#[allow(clippy::too_many_arguments)]
pub(in crate::matrix::collect) async fn messages_from(
    raw: Vec<TimelineEvent>,
    rules: &RoomVersionRules,
    room: Option<&Room>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
    profiles: &mut Profiles,
    yielder: &mut Yielder,
) -> Vec<Message> {
    let aggregated = aggregate_events(raw, rules, yielder).await;
    if let Some(room) = room {
        load_profiles_into(room, &aggregated.items, profiles, yielder).await;
    }
    build_messages(&aggregated, &profiles.known, own, ignored, now, yielder).await
}

pub(super) async fn build_messages(
    aggregated: &Aggregated,
    profiles: &HashMap<OwnedUserId, Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
    yielder: &mut Yielder,
) -> Vec<Message> {
    let mut messages = Vec::with_capacity(aggregated.items.len());
    for (idx, item) in aggregated.items.iter().enumerate() {
        if idx > 0 && idx.is_multiple_of(YIELD_CHECK_STRIDE) {
            yielder.maybe_yield().await;
        }
        if let Some(message) = convert_agg_item(item, aggregated, profiles, own, ignored, now) {
            messages.push(message);
        }
    }
    messages
}

fn profile_details(
    profiles: &HashMap<OwnedUserId, Profile>,
    user: &UserId,
) -> TimelineDetails<Profile> {
    match profiles.get(user) {
        Some(p) => TimelineDetails::Ready(p.clone()),
        None => TimelineDetails::Unavailable,
    }
}

pub(super) fn convert_agg_item(
    item: &AggItem,
    aggregated: &Aggregated,
    profiles: &HashMap<OwnedUserId, Profile>,
    own: &UserId,
    ignored: &HashSet<OwnedUserId>,
    now: &ZonedDateTime,
) -> Option<Message> {
    let is_own = item.sender == own;
    if !is_own && ignored.contains(&item.sender) {
        return None;
    }

    let profile = profile_details(profiles, &item.sender);
    let mut message = Message {
        id: item.event_id.to_string(),
        item: Some(ItemRef::Event(item.event_id.to_string())),
        encrypted: item.encryption_info.is_some()
            || matches!(item.kind, AggKind::UnableToDecrypt(_)),
        ..convert::begun(&item.sender, &profile, item.timestamp, is_own, now)
    };

    if item.is_msg_like() {
        message.reactions = item
            .reactions
            .entries
            .iter()
            .filter_map(|(key, senders)| convert::reaction(key, senders, own, ignored))
            .collect();

        if let Some(reply_id) = &item.in_reply_to {
            let original = aggregated
                .index_by_id
                .get(reply_id)
                .map(|&idx| &aggregated.items[idx]);
            let by = original.map(|original| profile_details(profiles, &original.sender));
            let original = original
                .zip(by.as_ref())
                .map(|(original, by)| (&*original.sender, by, original.said()));
            convert::answers(&mut message, reply_id, original, ignored);
        }

        if let Some(summary) = &item.thread_summary
            && summary.replies > 0
        {
            let (latest, latest_sender) = if let Some(sender_id) = &summary.latest_sender
                && !ignored.contains(sender_id)
            {
                let latest_profile = profile_details(profiles, sender_id);
                let text = summary
                    .latest_body
                    .as_deref()
                    .map(sanitize_line)
                    .unwrap_or_else(|| "a message".to_owned());
                (
                    Some((
                        sanitize_line(&convert::shown_name(&latest_profile, sender_id)),
                        truncate(text.trim(), 60),
                    )),
                    Some(sender_id.to_string()),
                )
            } else {
                (None, None)
            };
            message.thread = Some(ThreadSummary {
                replies: summary.replies,
                latest,
                latest_sender,
                unread: false,
                demo_replies: Vec::new(),
            });
        }
    }

    let says = match &item.kind {
        AggKind::Message { msgtype, mentions } => Says::Message {
            content: msgtype,
            mentions: mentions.as_ref(),
            edited: item.edited,
            sent: Some(&item.raw),
        },
        AggKind::Sticker(sticker) => Says::Sticker(sticker),
        AggKind::Poll(poll) => Says::Poll(poll_with_votes(poll)),
        AggKind::Redacted => Says::Deleted {
            by: Deleter::of(item.because.by.as_deref(), &item.sender, own),
            reason: item.because.reason.as_deref(),
        },
        AggKind::UnableToDecrypt(info) => Says::Locked(convert::utd_why(
            info.as_deref()
                .map(|info| UtdCause::determine(&item.raw, aggregated.device, info)),
        )),
        AggKind::MembershipChange {
            user_id,
            display_name,
            change,
            is_invite,
        } => Says::Membership {
            user: user_id,
            name: display_name.clone(),
            change: *change,
            invites: *is_invite,
        },
        AggKind::ProfileChange => Says::Profile,
        AggKind::OtherState { what, continues } => Says::State {
            what: what.clone(),
            continues: *continues,
        },
        AggKind::Call => Says::Call,
        AggKind::UnsupportedMessage => Says::Unsupported,
        AggKind::UnreadableEvent => Says::Unreadable,
    };
    convert::say(message, says, &item.sender, &profile, own, ignored)
}

/// `poll` with the votes that count.
fn poll_with_votes(poll: &AggPoll) -> convert::Poll {
    let mut ordered: Vec<&StoredPollResponse> = poll.responses.values().collect();
    ordered.sort_unstable_by_key(|r| r.seq);
    let compiled = compile_unstable_poll_results(
        &poll.poll_start,
        ordered.into_iter().map(|r| PollResponseData {
            sender: &r.sender,
            origin_server_ts: r.timestamp,
            selections: &r.answers,
        }),
        poll.end_time,
    );
    let votes = compiled
        .into_iter()
        .map(|(id, users)| {
            (
                id.to_owned(),
                users.into_iter().map(ToOwned::to_owned).collect(),
            )
        })
        .collect();
    convert::Poll {
        question: poll.poll_start.question.text.clone(),
        disclosed: matches!(poll.poll_start.kind, PollKind::Disclosed),
        max_selections: poll.poll_start.max_selections.into(),
        answers: poll
            .poll_start
            .answers
            .iter()
            .map(|a| (a.id.clone(), a.text.clone()))
            .collect(),
        votes,
        ended: poll.end_time.is_some(),
        edited: poll.has_been_edited,
        editable: false,
    }
}

pub(super) fn map_membership_change(change: &RumaMembershipChange<'_>) -> MembershipChange {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign ruma MembershipChange"
    )]
    match change {
        RumaMembershipChange::None => MembershipChange::None,
        RumaMembershipChange::Error => MembershipChange::Error,
        RumaMembershipChange::Joined => MembershipChange::Joined,
        RumaMembershipChange::Left => MembershipChange::Left,
        RumaMembershipChange::Banned => MembershipChange::Banned,
        RumaMembershipChange::Unbanned => MembershipChange::Unbanned,
        RumaMembershipChange::Kicked => MembershipChange::Kicked,
        RumaMembershipChange::Invited => MembershipChange::Invited,
        RumaMembershipChange::KickedAndBanned => MembershipChange::KickedAndBanned,
        RumaMembershipChange::InvitationAccepted => MembershipChange::InvitationAccepted,
        RumaMembershipChange::InvitationRejected => MembershipChange::InvitationRejected,
        RumaMembershipChange::InvitationRevoked => MembershipChange::InvitationRevoked,
        RumaMembershipChange::Knocked => MembershipChange::Knocked,
        RumaMembershipChange::KnockAccepted => MembershipChange::KnockAccepted,
        RumaMembershipChange::KnockRetracted => MembershipChange::KnockRetracted,
        RumaMembershipChange::KnockDenied => MembershipChange::KnockDenied,
        _ => MembershipChange::NotImplemented,
    }
}

#[cfg(test)]
mod tests;
