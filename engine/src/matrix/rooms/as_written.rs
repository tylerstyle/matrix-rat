//! Our own messages that are still on their way stand in the order they were written in.
//!
//! They are the last ones of a room's list. While the room is open, the SDK adds each at the end,
//! and all is well. When a room is opened (also after a restart, or a reload of the page), the SDK
//! lists anew what waits there: first the texts, then the files, because it keeps the two apart.
//! A text written after a photo would stand above it, perhaps out of view, and look lost. It goes
//! out after the photo all the same.
//!
//! So they are put in order by the time each was handed to the send queue, which the SDK keeps
//! with it.
//!
//! One that has just gone out is among them until the SDK shows it as one from the server, mostly a
//! few milliseconds later. It takes part, or a photo could jump below the text behind it for as long.

use std::collections::HashMap;
use std::sync::Arc;

use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;

use crate::model::Message;

#[cfg(test)]
mod tests;

/// Puts our messages at the end of `messages` that are still on their way in the order they were
/// written in. `messages` were made from `items`. Everything else stays where it is.
pub(super) fn in_order(messages: &mut [Message], items: &Vector<Arc<TimelineItem>>) {
    let written: HashMap<&str, MilliSecondsSinceUnixEpoch> = items
        .iter()
        .rev()
        // (An item that is no event is a line between two days, or the mark of what is read. Both may
        // stand among ours: once all is read, the SDK puts the mark at the very end.)
        .take_while(|item| item.as_event().is_none_or(|event| event.is_local_echo()))
        .filter_map(|item| {
            let at = item.as_event()?.local_created_at()?;
            Some((item.unique_id().0.as_str(), at))
        })
        .collect();
    if written.len() < 2 {
        return;
    }
    let places: Vec<(usize, MilliSecondsSinceUnixEpoch)> = messages
        .iter()
        .enumerate()
        .filter_map(|(place, message)| Some((place, *written.get(message.id.as_str())?)))
        .collect();
    if places.is_sorted_by_key(|(_, at)| *at) {
        return;
    }
    // (Those of the same millisecond stay as the SDK has them.)
    let mut sorted = places.clone();
    sorted.sort_by_key(|(_, at)| *at);
    let moved: Vec<Message> = sorted
        .iter()
        .map(|(place, _)| std::mem::take(&mut messages[*place]))
        .collect();
    for ((place, _), message) in places.into_iter().zip(moved) {
        messages[place] = message;
    }
}
