//! What is shown: the messages of a timeline as the app gets them. Each item of the SDK's
//! timeline is made into a message by [`crate::matrix::convert`]; here comes what takes the whole
//! list to know: who has read what, what is there twice, what is held up behind a message that
//! failed.
//!
//! The other way, from the app to the server, is [`super::to_send`].

use std::collections::HashSet;
use std::sync::Arc;

use matrix_sdk::Room;
use matrix_sdk::ruma::UserId;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;
use tokio::sync::watch;

use super::changed_polls::{ChangedPollsRx, on_their_way};
use super::{as_written, refused};
use crate::matrix::held_up::InQueue;
use crate::matrix::safety::IgnoredSet;
use crate::model::ItemRef;

/// `changed_polls`: ours that were changed while they waited.
/// `queue_waits`: the user is told that nothing goes out of the room's send queue now.
/// `queue`: what is in it that the timeline does not say.
#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare_messages(
    room: &Room,
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    ignored: &watch::Receiver<IgnoredSet>,
    own_room_names: &crate::matrix::people::OwnRoomNames,
    bridge: &crate::matrix::bridge::RoomBridge,
    bridges: &crate::matrix::bridge::BridgeStates,
    readers: &mut crate::matrix::receipts::Names,
    dedup: &mut crate::matrix::convert::EventDedup,
    reuse: &mut crate::matrix::convert::Reuse,
    requests: &mut crate::matrix::asked::Requests,
    changed_polls: &ChangedPollsRx,
    queue_waits: bool,
    queue: &InQueue,
    deletions: &mut refused::Deletions,
) -> Vec<crate::model::Message> {
    // The set is taken out of the channel first: holding the borrow over a conversion of
    // the whole room would hold the channel's lock, and a change of the list would wait.
    let ignored = IgnoredSet::clone(&ignored.borrow());
    let mut messages = reuse.convert(items, own, &ignored);
    crate::matrix::bridge::clear_known_bridge_shields(room, &mut messages, items, bridge, bridges)
        .await;
    changed_polls.mark(&mut messages, on_their_way(items), own, &ignored);
    refused::mark(&mut messages, &queue.refused, deletions, own, &ignored);
    mark_held(&mut messages, queue_waits, &queue.votes, deletions);
    let own_name = crate::matrix::people::room_own_display_name(room, own_room_names).await;
    crate::matrix::convert::apply_own_display_name(&mut messages, own_name.as_deref());
    readers
        .annotate(room, &mut messages, items, own, &ignored)
        .await;
    dedup.dedup(&mut messages);
    requests.annotate(room, items, &mut messages);
    // Namesakes the SDK does not know of, among what is loaded.
    crate::model::mark_namesakes(&mut messages);
    as_written::in_order(&mut messages, items);
    messages
}

/// Marks our messages still on their way as held up, if nothing goes out of the room's send queue
/// (`queue_waits`: there is no connection, or something in another conversation of the room was
/// refused) or something here could not be sent. Such a failure blocks the queue (one the server
/// refused) or stops it (one taken as passing), so nothing after it goes out until it is tried again
/// or discarded. The queue says so itself, but a moment after the failure is shown.
///
/// Done on the whole list after [`Reuse`](crate::matrix::convert::Reuse): whether a message is held
/// depends on other items, and a message `Reuse` hands back unchanged must still follow them.
///
/// The same goes for our changes to messages. One that is only on its way is not said to wait, unless it
/// is one of the `deletions` that were refused. Of a vote the timeline does not say that it is on its way:
/// the polls with one of ours in the send queue are `votes`.
pub(super) fn mark_held(
    messages: &mut [crate::model::Message],
    queue_waits: bool,
    votes: &HashSet<String>,
    deletions: &refused::Deletions,
) {
    let waits = queue_waits || messages.iter().any(crate::model::Message::failed_any);
    for message in messages {
        message.held = waits && message.own && message.state == crate::model::SendState::Sending;
        if !waits {
            message.waits = crate::model::ChangesWaiting {
                deletion: deletions.has(message),
                ..Default::default()
            };
        } else if let (Some(_), Some(ItemRef::Event(poll))) = (&message.poll, &message.item) {
            message.waits.vote = votes.contains(poll);
        }
    }
}
