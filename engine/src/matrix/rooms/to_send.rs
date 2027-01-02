//! What is sent, before the send queue gets it. Whatever has to be asked of the server first (the
//! message that is answered, the one that is changed) is asked here, where it can be given up: the
//! SDK would ask for it itself, in the middle of the queueing.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use matrix_sdk::Client;
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::room::reply::{EnforceThread, Reply};
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::relation::{Reply as Answers, Thread};
use matrix_sdk::ruma::events::room::message::{
    AddMentions, Relation, RelationWithoutReplacement, ReplyWithinThread, RoomMessageEventContent,
    RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::events::{AnyMessageLikeEventContent, Mentions};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedTransactionId};
use matrix_sdk::send_queue::{RoomSendQueueUpdate, SendHandle, SendQueueUpdate};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{
    EventSendState, EventTimelineItem, Timeline, TimelineItem, TimelineItemContent,
};
use tokio::sync::broadcast::error::RecvError;

use super::content_without_relation;
use crate::format::Outgoing;
use crate::locks::lock_or_recover;
use crate::matrix::{MatrixEvent, MatrixEventTx, SdkResult};
use crate::model::ItemRef;
use crate::rt;

/// How often it is looked whether it was heard that a message went out.
pub(super) const HEARD_LOOK: Duration = Duration::from_millis(50);
/// How often at most, for one that is not there any more. It leaves the send queue a moment before
/// that is heard.
pub(super) const HEARD_LOOKS: usize = 20;
/// Where the content of a message says which other one it belongs to.
const RELATES_TO: &str = "m.relates_to";
/// Of how many messages that went out it is kept what became of them.
const WENT: usize = 500;
/// How many of our messages that a timeline shows are looked at, the newest first.
const LOOKED_AT: usize = 50;

/// What became of the messages that went out lately: the id each has from the server, by its number
/// in the send queue. The timeline forgets that number at once, but whoever wants to change or
/// delete the message may know no other yet.
///
/// The app is told, too ([`MatrixEvent::MessageWent`]): it may keep a change of such a message.
/// What is not heard here is found in the timeline ([`Found`]).
#[derive(Clone)]
pub(super) struct Went {
    lately: Arc<Mutex<VecDeque<(OwnedTransactionId, OwnedEventId)>>>,
    /// How often news were missed.
    missed: Arc<AtomicUsize>,
    events: MatrixEventTx,
}

impl Went {
    /// Listens to the send queue of `client`, until the task it does that in is stopped.
    pub(super) fn listen(client: &Client, events: MatrixEventTx) -> (Self, rt::JoinHandle<()>) {
        let went = Self {
            lately: Arc::default(),
            missed: Arc::default(),
            events,
        };
        let mut news = client.send_queue().subscribe();
        let hears = went.clone();
        let listens = rt::spawn(async move { while hears.hear(news.recv().await) {} });
        (went, listens)
    }

    /// False once there is nothing more to come.
    fn hear(&self, news: Result<SendQueueUpdate, RecvError>) -> bool {
        match news {
            Ok(SendQueueUpdate {
                update:
                    RoomSendQueueUpdate::SentEvent {
                        transaction_id,
                        event_id,
                    },
                ..
            }) => self.tell(transaction_id, event_id),
            Ok(_) => {}
            // More may be sent at once than the send queue keeps the news of.
            Err(RecvError::Lagged(_)) => {
                self.missed.fetch_add(1, Ordering::Relaxed);
            }
            Err(RecvError::Closed) => return false,
        }
        true
    }

    pub(super) fn tell(&self, number: OwnedTransactionId, sent: OwnedEventId) {
        let _ = self.events.send(MatrixEvent::MessageWent {
            number: number.to_string(),
            event_id: sent.to_string(),
        });
        let mut lately = lock_or_recover(&self.lately);
        if lately.len() == WENT {
            lately.pop_front();
        }
        lately.push_back((number, sent));
    }

    /// Counts how often news were missed: a message may have gone out in between without a word.
    pub(super) fn missed(&self) -> usize {
        self.missed.load(Ordering::Relaxed)
    }

    /// The id from the server of the message with this `number`, if it went out lately.
    pub(super) fn sent_as(&self, number: &OwnedTransactionId) -> Option<OwnedEventId> {
        let lately = lock_or_recover(&self.lately);
        let found = lately.iter().rev().find(|(theirs, _)| theirs == number);
        found.map(|(_, sent)| sent.clone())
    }
}

/// Which of our messages a timeline shows by the id from the server. The app may know one by its
/// number in the send queue still, for a change that it keeps: nobody heard that the message went
/// out if the worker was started again right then, or if too many went at once ([`Went`]).
///
/// This has the ids that were found last, so that each is told of once.
#[derive(Default)]
pub(super) struct Found(HashSet<OwnedEventId>);

impl Found {
    /// What is new among `items`: the number and the id of each.
    pub(super) fn look(&mut self, items: &Vector<Arc<TimelineItem>>) -> Vec<(String, String)> {
        let events = items.iter().rev().filter_map(|item| item.as_event());
        let ours = events.filter(|item| item.is_own());
        let sent = ours.filter_map(|item| Some((item, item.event_id()?.to_owned())));
        let mut news = Vec::new();
        let mut found = HashSet::new();
        for (item, id) in sent.take(LOOKED_AT) {
            if !self.0.contains(&id)
                && let Some(number) = number_of(item)
            {
                news.push((number.to_string(), id.to_string()));
            }
            found.insert(id);
        }
        self.0 = found;
        news
    }
}

/// A message for the conversation of `timeline`: in the thread `thread`, where it is one, and as
/// an answer to `reply_to`, which is loaded if it is not at hand.
pub(super) async fn message(
    timeline: &Timeline,
    thread: Option<&str>,
    message: &Outgoing,
    reply_to: Option<&str>,
) -> Result<RoomMessageEventContent> {
    placed(
        timeline,
        thread,
        content_without_relation(message)?,
        reply_to,
    )
    .await
}

/// [`message`], for one that is written down already.
pub(in crate::matrix) async fn placed(
    timeline: &Timeline,
    thread: Option<&str>,
    content: RoomMessageEventContentWithoutRelation,
    reply_to: Option<&str>,
) -> Result<RoomMessageEventContent> {
    let thread = thread.map(event_id).transpose()?;
    let Some(reply_to) = reply_to else {
        let relation = match thread {
            Some(root) => Some(Relation::Thread(in_thread(timeline, root).await)),
            None => None,
        };
        return Ok(content.with_relation(relation));
    };
    let reply = Reply {
        event_id: event_id(reply_to)?,
        enforce_thread: match thread {
            Some(_) => EnforceThread::Threaded(ReplyWithinThread::Yes),
            None => EnforceThread::MaybeThreaded,
        },
        add_mentions: AddMentions::Yes,
    };
    let answer = timeline.room().make_reply_event(content, reply);
    answer.await.sdk()
}

/// What a file that is sent like a [`message`] says of that conversation, and whom it mentions:
/// those in `mentions`, and whoever is answered. For the content of its message as a whole
/// (`extra_content`), as the send queue would load what is answered again for it.
pub(in crate::matrix) async fn relation(
    timeline: &Timeline,
    thread: Option<&str>,
    mentions: Option<Mentions>,
    reply_to: Option<&str>,
) -> Result<(
    Option<serde_json::Map<String, serde_json::Value>>,
    Option<Mentions>,
)> {
    let mut nothing = RoomMessageEventContentWithoutRelation::text_plain("");
    nothing.mentions = mentions;
    let mut message = placed(timeline, thread, nothing, reply_to).await?;
    let mentions = message.mentions.take();
    let serde_json::Value::Object(mut said) = serde_json::to_value(&message)? else {
        bail!("it could not be written down");
    };
    said.retain(|key, _| key == RELATES_TO);
    Ok(((!said.is_empty()).then_some(said), mentions))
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

/// What one of our messages is changed into.
#[derive(Clone)]
pub(super) enum New {
    Message(RoomMessageEventContentWithoutRelation),
    Poll {
        fallback: String,
        block: UnstablePollStartContentBlock,
    },
}

/// A change of one of our messages, for the send queue.
pub(super) enum Change {
    /// The message is with the server: this goes there, too.
    Sent(AnyMessageLikeEventContent),
    /// The message waits to be sent: this takes its place.
    Waits {
        handle: SendHandle,
        content: AnyMessageLikeEventContent,
    },
}

/// Why `item`, a message of ours that waits, could not be sent, if `timeline` says so now.
pub(super) async fn failure_in(
    timeline: &Timeline,
    item: &ItemRef,
) -> Option<Arc<matrix_sdk::Error>> {
    let ItemRef::Transaction(number) = item else {
        return None;
    };
    let item = queued_as(timeline, &number.as_str().into()).await?;
    failure_of(&item).cloned()
}

/// The same of what the timeline shows of it.
pub(super) fn failure_of(item: &EventTimelineItem) -> Option<&Arc<matrix_sdk::Error>> {
    match item.send_state()? {
        EventSendState::SendingFailed { error, .. } => Some(error),
        EventSendState::NotSentYet { .. } | EventSendState::Sent { .. } => None,
    }
}

/// What changes `item`, a message of ours that `timeline` shows, into `new`. One that is with the
/// server is loaded, if it is not at hand. `gone`: it is known to have left the send queue, also
/// if `went` has not heard yet what became of it, which is waited for then.
pub(super) async fn change(
    timeline: &Timeline,
    went: &Went,
    item: &ItemRef,
    new: New,
    gone: bool,
) -> Result<Change> {
    let sent = match item {
        ItemRef::Event(id) => event_id(id)?,
        ItemRef::Transaction(id) => {
            let id = OwnedTransactionId::from(id.as_str());
            let mut looks = 0;
            loop {
                if let Some(sent) = went.sent_as(&id) {
                    break sent;
                }
                match queued_as(timeline, &id).await {
                    Some(item) => {
                        if let Some(sent) = item.event_id() {
                            break sent.to_owned();
                        }
                        if let Some(handle) = item.local_echo_send_handle()
                            && !gone
                        {
                            return Ok(Change::Waits {
                                handle,
                                content: in_place_of(timeline, item.content(), new).await?,
                            });
                        }
                    }
                    None if looks == HEARD_LOOKS => bail!("that message is not here any more"),
                    None => looks += 1,
                }
                rt::sleep(HEARD_LOOK).await;
            }
        }
    };
    let new = match new {
        New::Message(message) => EditedContent::RoomMessage(message),
        New::Poll { fallback, block } => EditedContent::PollStart {
            fallback_text: fallback,
            new_content: block,
        },
    };
    let change = timeline.room().make_edit_event(&sent, new).await.sdk()?;
    Ok(Change::Sent(change))
}

/// What `timeline` shows of the message that went into the send queue with the number `id`, which
/// may have come back from the server since.
async fn queued_as(timeline: &Timeline, id: &OwnedTransactionId) -> Option<EventTimelineItem> {
    let items = timeline.items().await;
    items
        .iter()
        .rev()
        .filter_map(|item| item.as_event())
        .filter(|item| item.is_own())
        .find(|item| number_of(item).as_ref() == Some(id))
        .cloned()
}

/// The number that `item`, a message of ours, had or has in the send queue. The server sends it
/// back with the message, to the device that sent it.
fn number_of(item: &EventTimelineItem) -> Option<OwnedTransactionId> {
    #[derive(serde::Deserialize)]
    struct Unsigned {
        transaction_id: Option<OwnedTransactionId>,
    }
    if let Some(number) = item.transaction_id() {
        return Some(number.to_owned());
    }
    let unsigned = item.original_json()?.get_field::<Unsigned>("unsigned");
    unsigned.ok()??.transaction_id
}

/// `new` in the place of a message that waits to be sent and says `old`: it stays in its thread,
/// and the answer to what it answered.
///
/// What only stands in a thread is not taken for an answer to the message before it: the timeline
/// of a thread leaves out what such a one points to, the timeline of a room shows no messages of
/// threads, and one opened around an older message shows none that wait (matrix-sdk-ui 0.21.0).
/// As with the SDK's own way to do this, whoever is answered is not mentioned any more.
async fn in_place_of(
    timeline: &Timeline,
    old: &TimelineItemContent,
    new: New,
) -> Result<AnyMessageLikeEventContent> {
    let answers = old.in_reply_to().map(|answered| answered.event_id);
    let thread = match (old.thread_root(), &answers) {
        (Some(root), Some(answered)) => Some(Thread::reply(root, answered.clone())),
        (Some(root), None) => Some(in_thread(timeline, root).await),
        (None, _) => None,
    };
    Ok(match new {
        New::Message(message) if old.is_message() => {
            let relation = match (thread, answers) {
                (Some(thread), _) => Some(Relation::Thread(thread)),
                (None, Some(answered)) => Some(Relation::Reply(Answers::with_event_id(answered))),
                (None, None) => None,
            };
            message.with_relation(relation).into()
        }
        New::Poll { fallback, block } if old.is_poll() => {
            let mut poll = NewUnstablePollStartEventContent::plain_text(fallback, block);
            poll.relates_to = thread.map(RelationWithoutReplacement::Thread);
            UnstablePollStartEventContent::New(poll).into()
        }
        New::Message(_) | New::Poll { .. } => bail!("that message is of another kind"),
    })
}
