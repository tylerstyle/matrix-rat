//! What is sent, before the send queue gets it. Whatever has to be asked of the server first (the
//! message that is answered, the one that is changed) is asked here, where it can be given up: the
//! SDK would ask for it itself, in the middle of the queueing.

use anyhow::{Result, anyhow};
use matrix_sdk::room::reply::{EnforceThread, Reply};
use matrix_sdk::ruma::events::relation::Thread;
use matrix_sdk::ruma::events::room::message::{
    AddMentions, Relation, ReplyWithinThread, RoomMessageEventContent,
};
use matrix_sdk::ruma::{EventId, OwnedEventId};
use matrix_sdk_ui::timeline::Timeline;

use super::{content, content_without_relation};
use crate::format::Outgoing;
use crate::matrix::SdkResult;

/// A message for the conversation of `timeline`: in the thread `thread`, where it is one, and as
/// an answer to `reply_to`, which is loaded if it is not at hand.
pub(super) async fn message(
    timeline: &Timeline,
    thread: Option<&str>,
    message: &Outgoing,
    reply_to: Option<&str>,
) -> Result<RoomMessageEventContent> {
    let thread = thread.map(event_id).transpose()?;
    let Some(reply_to) = reply_to else {
        let mut content = content(message)?;
        if let Some(root) = thread {
            content.relates_to = Some(Relation::Thread(in_thread(timeline, root).await));
        }
        return Ok(content);
    };
    let reply = Reply {
        event_id: event_id(reply_to)?,
        enforce_thread: match thread {
            Some(_) => EnforceThread::Threaded(ReplyWithinThread::Yes),
            None => EnforceThread::MaybeThreaded,
        },
        add_mentions: AddMentions::Yes,
    };
    timeline
        .room()
        .make_reply_event(content_without_relation(message)?, reply)
        .await
        .sdk()
}

fn event_id(id: &str) -> Result<OwnedEventId> {
    EventId::parse(id).map_err(|_| anyhow!("invalid event id"))
}

/// What puts something into the thread `root`, which `timeline` shows. A client that knows no
/// threads shows it as an answer to the last message there that is known (as the SDK has it, which
/// loads that message once more for it, and then uses its id alone).
async fn in_thread(timeline: &Timeline, root: OwnedEventId) -> Thread {
    let items = timeline.items().await;
    let last = items
        .iter()
        .rev()
        .find_map(|item| item.as_event()?.event_id());
    let last = last.map_or_else(|| root.clone(), ToOwned::to_owned);
    Thread::plain(root, last)
}
