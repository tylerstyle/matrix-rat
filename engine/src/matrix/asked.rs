//! Requests to verify, as the chat they were made in shows them: that somebody asked, and what
//! became of it, as far as the chat itself tells. Their sender puts words into them for apps
//! that know nothing of verifying ("your client does not support …"); those are not shown.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::event_handler::EventHandlerDropGuard;
use matrix_sdk::ruma::events::key::verification::cancel::CancelCode;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, MessageLikeEventType, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::{EventId, OwnedEventId, OwnedUserId, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{EventTimelineItem, TimelineItem};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use crate::model::Message;
use crate::rt;
use crate::time::Instant;

/// What stands in the chat for a request.
pub(super) const ASKED: &str = "Asked to verify";

/// How many requests of a timeline, the newest ones, say what became of them, and how many
/// events that refer to one are looked at.
const MOST: usize = 50;
const MOST_STEPS: usize = 200;

/// How long the store may take to say it of one. The timeline does not wait for it
/// ([`Looks`]).
const LOOK: Duration = Duration::from_secs(1);

/// What the store has said is told this often while there is more to look for: each time the
/// whole timeline is sent anew.
const TELL: Duration = Duration::from_millis(250);

/// One line saying what a message is, for the kinds that need no words of ours but this one.
pub(super) fn body(message: &MessageType) -> String {
    if let MessageType::VerificationRequest(_) = message {
        return "asked to verify".to_owned();
    }
    message.body().to_owned()
}

/// What became of a request. That it was completed does not say that somebody is verified:
/// their identity can be another one by now. The person's details say that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Became {
    Completed,
    EmojiDiffered,
    KeysDiffered,
    TimedOut,
    Cancelled,
}

impl Became {
    fn line(self) -> String {
        let words = match self {
            Self::Completed => "completed",
            Self::EmojiDiffered => "⚠ the emoji did not match",
            Self::KeysDiffered => "⚠ the keys did not match",
            Self::TimedOut => "timed out",
            Self::Cancelled => "cancelled",
        };
        format!("{ASKED} · {words}")
    }

    /// As `steps` tell, the events that refer to the request of `asker` to `asked`: nobody
    /// else has a say in it. `None` while it is open, and for one that nobody answered.
    fn told_by(steps: &[AnySyncMessageLikeEvent], asker: &UserId, asked: &UserId) -> Option<Self> {
        let mut done = (false, false);
        let mut ended = None;
        for step in steps {
            let sender = step.sender();
            if sender != asker && sender != asked {
                continue;
            }
            #[expect(
                clippy::wildcard_enum_match_arm,
                reason = "foreign ruma AnySyncMessageLikeEvent and CancelCode"
            )]
            match step {
                AnySyncMessageLikeEvent::KeyVerificationDone(SyncMessageLikeEvent::Original(_)) => {
                    done.0 |= sender == asker;
                    done.1 |= sender == asked;
                }
                AnySyncMessageLikeEvent::KeyVerificationCancel(SyncMessageLikeEvent::Original(
                    cancel,
                )) => {
                    let why = match &cancel.content.code {
                        CancelCode::MismatchedSas => Self::EmojiDiffered,
                        CancelCode::KeyMismatch
                        | CancelCode::UserMismatch
                        | CancelCode::MismatchedCommitment => Self::KeysDiffered,
                        CancelCode::Timeout => Self::TimedOut,
                        _ => Self::Cancelled,
                    };
                    // A warning stays, whatever else is said.
                    if ended.is_none() || matches!(why, Self::EmojiDiffered | Self::KeysDiffered) {
                        ended = Some(why);
                    }
                }
                _ => {}
            }
        }
        let warned = matches!(ended, Some(Self::EmojiDiffered | Self::KeysDiffered));
        if done == (true, true) && !warned {
            Some(Self::Completed)
        } else {
            ended
        }
    }
}

/// The requests in the timeline of a room, and what is known of them.
#[derive(Default)]
pub(super) struct Requests {
    /// `None`: it is open, or still looked for.
    known: HashMap<OwnedEventId, Option<Became>>,
    /// From the first request on.
    looks: Option<Looks>,
}

impl Requests {
    /// One of them may be over by now.
    pub(super) fn look_again(&mut self) {
        self.known.retain(|_, became| became.is_some());
        // What it is about to say of an open one may be out of date.
        self.looks = None;
    }

    /// Has the requests among `messages`, which `items` were made into, say what became of
    /// them, as far as that is known. The rest is looked for meanwhile ([`Self::found`]).
    pub(super) fn annotate(
        &mut self,
        room: &Room,
        items: &Vector<Arc<TimelineItem>>,
        messages: &mut [Message],
    ) {
        let requests = items.iter().rev().filter_map(|item| {
            let event = item.as_event()?;
            Some((event, asks(event)?, event.event_id()?))
        });
        for (event, asked, id) in requests.take(MOST) {
            let Some(became) = self.known.get(id) else {
                let looks = self.looks.get_or_insert_with(|| Looks::of(room.clone()));
                let _ = looks.wanted.send(Wanted {
                    id: id.to_owned(),
                    asker: event.sender().to_owned(),
                    asked: asked.to_owned(),
                });
                self.known.insert(id.to_owned(), None);
                continue;
            };
            let Some(became) = became else { continue };
            let message = messages
                .iter_mut()
                .find(|message| message.event_id() == Some(id.as_str()));
            if let Some(message) = message {
                message.body = became.line();
            }
        }
    }

    /// Ready once more is known of them than the last [`Self::annotate`] could say. It may be
    /// dropped before that.
    pub(super) async fn found(&mut self) {
        let Some(looks) = &mut self.looks else {
            return std::future::pending().await;
        };
        let Some(found) = looks.found.recv().await else {
            return std::future::pending().await;
        };
        for (id, became) in found {
            self.known.insert(id, Some(became));
        }
    }
}

/// A request to look for.
struct Wanted {
    id: OwnedEventId,
    asker: OwnedUserId,
    asked: OwnedUserId,
}

/// Asks the store what became of requests, one after the other, beside the timeline: with
/// many of them, or a store that is slow, the open room would wait for that long.
struct Looks {
    wanted: UnboundedSender<Wanted>,
    found: UnboundedReceiver<Vec<(OwnedEventId, Became)>>,
    _looking: rt::JoinSet<()>,
}

impl Looks {
    fn of(room: Room) -> Self {
        let (wanted, mut requests) = unbounded_channel::<Wanted>();
        let (tell, found) = unbounded_channel();
        let mut looking = rt::JoinSet::new();
        looking.spawn(async move {
            let mut told = Instant::now();
            let mut over = Vec::new();
            while let Some(request) = requests.recv().await {
                let look = became(&room, &request.id, &request.asker, &request.asked);
                if let Ok(Some(became)) = rt::timeout(LOOK, look).await {
                    over.push((request.id, became));
                }
                if !over.is_empty() && (requests.is_empty() || told.elapsed() >= TELL) {
                    told = Instant::now();
                    if tell.send(std::mem::take(&mut over)).is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            wanted,
            found,
            _looking: looking,
        }
    }
}

/// The room whose store takes its time, for the tests.
#[cfg(test)]
pub(super) const SLOW: &str = "!slow-store:localhost";

/// Who is asked in `event`, if that is a request.
fn asks(event: &EventTimelineItem) -> Option<&UserId> {
    let MessageType::VerificationRequest(request) = event.content().as_message()?.msgtype() else {
        return None;
    };
    Some(&request.to)
}

async fn became(room: &Room, id: &EventId, asker: &UserId, asked: &UserId) -> Option<Became> {
    #[cfg(test)]
    if room.room_id() == SLOW {
        rt::sleep(LOOK / 2).await;
    }
    let (cache, _tasks) = super::cache::room(room).await?;
    let steps = cache.find_event_relations(id, Some(vec![RelationType::Reference]));
    let steps: Vec<_> = steps
        .await
        .ok()?
        .iter()
        .rev()
        .take(MOST_STEPS)
        .filter_map(|step| match step.raw().deserialize() {
            Ok(AnySyncTimelineEvent::MessageLike(step)) => Some(step),
            Ok(AnySyncTimelineEvent::State(_)) | Err(_) => None,
        })
        .collect();
    Became::told_by(&steps, asker, asked)
}

/// Has the open room look again when a verification in a chat is over: that comes with an
/// event the timeline does not show, so nothing else tells it.
pub(super) struct Ends {
    _handler: EventHandlerDropGuard,
    _teller: rt::JoinSet<()>,
}

impl Ends {
    /// `refresh`: what the open room listens to.
    pub(super) fn follow(client: &Client, refresh: Arc<watch::Sender<u64>>) -> Self {
        let (tell, mut ends) = unbounded_channel();
        let handler =
            client.add_event_handler(move |event: AnySyncMessageLikeEvent, room: Room| {
                if matches!(
                    event.event_type(),
                    MessageLikeEventType::KeyVerificationDone
                        | MessageLikeEventType::KeyVerificationCancel
                ) {
                    let _ = tell.send((room, event.event_id().to_owned()));
                }
                async {}
            });
        let mut teller = rt::JoinSet::new();
        teller.spawn(async move {
            while let Some(mut end) = ends.recv().await {
                // Many at once are one reason to look.
                while let Ok(next) = ends.try_recv() {
                    end = next;
                }
                is_stored(&end.0, &end.1).await;
                refresh.send_modify(|n| *n = n.wrapping_add(1));
            }
        });
        Self {
            _handler: client.event_handler_drop_guard(handler),
            _teller: teller,
        }
    }
}

/// Waits until the event cache has `event`, but not for long: it takes the events of a sync in
/// by itself, beside the handlers.
async fn is_stored(room: &Room, event: &EventId) {
    let Some((cache, _tasks)) = super::cache::room(room).await else {
        return;
    };
    for delay in [0, 50, 100, 200, 400, 800] {
        rt::sleep(Duration::from_millis(delay)).await;
        if matches!(cache.find_event(event).await, Ok(Some(_))) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;
    use serde_json::json;

    use super::*;

    fn step(kind: &str, sender: &UserId, code: &str) -> AnySyncMessageLikeEvent {
        let mut content = json!({
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$request" },
        });
        if kind == "cancel" {
            content["code"] = code.into();
            content["reason"] = "words of theirs".into();
        }
        serde_json::from_value(json!({
            "type": format!("m.key.verification.{kind}"), "event_id": "$step",
            "sender": sender, "origin_server_ts": 1_000, "content": content,
        }))
        .unwrap()
    }

    /// Only the two whom it is about have a say, a verification is completed once both of them
    /// say so, and a warning is never lost.
    #[test]
    fn what_became_of_a_request_is_what_the_two_of_them_say() {
        let (ann, bob, eve) = (
            user_id!("@ann:example.org"),
            user_id!("@bob:example.org"),
            user_id!("@eve:example.org"),
        );
        let done = |who: &UserId| step("done", who, "");
        let cancel = |who: &UserId, code: &str| step("cancel", who, code);
        for (steps, became) in [
            (vec![], None),
            (vec![done(ann)], None),
            (vec![done(ann), done(ann), done(eve)], None),
            (vec![done(ann), done(bob)], Some(Became::Completed)),
            (vec![cancel(eve, "m.user")], None),
            (vec![cancel(bob, "m.user")], Some(Became::Cancelled)),
            (
                vec![cancel(bob, "org.example.why")],
                Some(Became::Cancelled),
            ),
            (vec![cancel(ann, "m.timeout")], Some(Became::TimedOut)),
            (
                vec![done(ann), cancel(bob, "m.user")],
                Some(Became::Cancelled),
            ),
            (
                vec![cancel(ann, "m.user"), cancel(bob, "m.mismatched_sas")],
                Some(Became::EmojiDiffered),
            ),
            (
                vec![cancel(bob, "m.key_mismatch"), done(ann), done(bob)],
                Some(Became::KeysDiffered),
            ),
        ] {
            assert_eq!(Became::told_by(&steps, ann, bob), became, "{steps:?}");
        }
        assert_eq!(Became::Completed.line(), "Asked to verify · completed");
        assert!(Became::EmojiDiffered.line().contains("⚠"));
    }
}
