//! What is shown: the messages of a timeline as the app gets them. Each item of the SDK's
//! timeline is made into a message by [`crate::matrix::convert`]; here comes what takes the whole
//! list to know: who has read what, what is there twice, what is held up behind a message that
//! failed.
//!
//! The other way, from the app to the server, is [`super::to_send`].

use std::sync::Arc;

use matrix_sdk::Room;
use matrix_sdk::ruma::UserId;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;
use tokio::sync::watch;

use super::as_written;
use crate::matrix::safety::IgnoredSet;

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
) -> Vec<crate::model::Message> {
    // The set is taken out of the channel first: holding the borrow over a conversion of
    // the whole room would hold the channel's lock, and a change of the list would wait.
    let ignored = IgnoredSet::clone(&ignored.borrow());
    let mut messages = reuse.convert(items, own, &ignored);
    crate::matrix::bridge::clear_known_bridge_shields(room, &mut messages, items, bridge, bridges)
        .await;
    mark_held(&mut messages);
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

/// Marks our messages still on their way as held up when something in the room could
/// not be sent: a failure blocks the room's send queue (one the server refused) or
/// stops it (one taken as passing), so nothing after it goes out until it is tried
/// again or discarded. Done on the whole list after [`Reuse`](crate::matrix::convert::Reuse):
/// whether a message is held depends on other items, and a message `Reuse` hands back
/// unchanged must still follow them. Only what is loaded is seen.
///
/// The same goes for our changes to messages: those on their way wait only if something failed.
pub(super) fn mark_held(messages: &mut [crate::model::Message]) {
    let blocked = messages.iter().any(crate::model::Message::failed_any);
    for message in messages {
        message.held = blocked && message.own && message.state == crate::model::SendState::Sending;
        if !blocked {
            message.waits = crate::model::ChangesWaiting::default();
        }
    }
}
