//! Polls of ours that were changed before the server had them.
//!
//! Such a change takes the place of the poll in the send queue, like that of a text. But the timeline of
//! the SDK takes in only the change of a text (matrix-sdk-ui 0.21.0, `replace_local_echo`). It goes on
//! showing the poll as it was until the server has it, which can take hours without a connection: the change
//! would seem to be lost, and whoever makes the next one would begin with the old question.
//!
//! So what was put into the queue is kept here, by its number there, and laid over the poll for as long as
//! the timeline shows it as one that is on its way. (A timeline that is opened after the change reads the
//! queue and has it right by itself.)
//!
//! With the change the queue also forgets that the server had refused the poll, and sends it again at once.
//! Of that the timeline is not told either, and goes on saying that it was not sent. So the failure that the
//! poll had when it was changed is not shown any more. By the time the chat hears of the change, the server
//! may have refused it again. That is another failure, and is shown, even if it says the same. (The SDK
//! can be made to tell the timeline, with `SendHandle::unwedge`. But the poll may be sent or refused again
//! by then, and it would count as waiting once more, or be sent once more.)

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartContentBlock;
use matrix_sdk::ruma::{OwnedTransactionId, OwnedUserId, TransactionId, UserId};
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{TimelineEventItemId, TimelineItem};
use tokio::sync::watch;

use super::to_send::{New, failure_of};
use crate::matrix::convert;
use crate::model::{ItemRef, Message, SendState};

/// How many changed polls are remembered, the last ones. An older one is shown as it was once more, until
/// the server has it.
const KEPT: usize = 500;

/// A poll that was changed in the send queue. (No `Debug` on purpose: it holds what is asked.)
struct Changed {
    /// That of the poll in the queue.
    number: OwnedTransactionId,
    into: UnstablePollStartContentBlock,
    /// Why it had not been sent when it was changed. (It is held here, so no later failure can have the
    /// same address.)
    failed: Option<Arc<matrix_sdk::Error>>,
}

/// The last one at the end, and none twice.
type Polls = VecDeque<Changed>;

#[derive(Clone, Default)]
pub(super) struct ChangedPolls(watch::Sender<Polls>);

/// What an open timeline knows of [`ChangedPolls`].
pub(super) struct ChangedPollsRx(watch::Receiver<Polls>);

impl ChangedPolls {
    /// `item` says `new` in the send queue from now on. `failed`: why it could not be sent before, if the
    /// timeline says so. (What is not a poll is left to the timeline.)
    pub(super) fn is_changed(
        &self,
        item: &ItemRef,
        new: &New,
        failed: Option<Arc<matrix_sdk::Error>>,
    ) {
        let (ItemRef::Transaction(number), New::Poll { block, .. }) = (item, new) else {
            return;
        };
        self.0.send_modify(|polls| {
            polls.retain(|one| one.number.as_str() != number.as_str());
            if polls.len() == KEPT {
                polls.pop_front();
            }
            polls.push_back(Changed {
                number: number.as_str().into(),
                into: block.clone(),
                failed,
            });
        });
    }

    pub(super) fn subscribe(&self) -> ChangedPollsRx {
        ChangedPollsRx(self.0.subscribe())
    }
}

impl ChangedPollsRx {
    /// Until another poll was changed.
    pub(super) async fn changed(&mut self) {
        if self.0.changed().await.is_err() {
            std::future::pending().await
        }
    }

    /// Has those of the `messages` say what they were changed into that are still on their way
    /// ([`on_their_way`]).
    pub(super) fn mark<'a>(
        &self,
        messages: &mut [Message],
        on_their_way: impl Iterator<Item = OnItsWay<'a>>,
        own: &UserId,
        ignored: &HashSet<OwnedUserId>,
    ) {
        let polls = self.0.borrow();
        if polls.is_empty() {
            return;
        }
        for one in on_their_way {
            let Some(changed) = polls.iter().find(|changed| *changed.number == *one.number) else {
                continue;
            };
            let item = match one.item {
                TimelineEventItemId::EventId(id) => ItemRef::Event(id.to_string()),
                TimelineEventItemId::TransactionId(id) => ItemRef::Transaction(id.to_string()),
            };
            let is_it = |message: &&mut Message| message.item.as_ref() == Some(&item);
            // (Once it was sent it can be changed again before a sync brings it. That the timeline shows.)
            let Some(message) = messages.iter_mut().find(is_it).filter(|it| !it.edited) else {
                continue;
            };
            convert::lay_poll_over(message, changed.into.clone(), own, ignored);
            let failures = one.failed.zip(changed.failed.as_ref());
            if failures.is_some_and(|(now, before)| Arc::ptr_eq(now, before)) {
                message.state = SendState::Sending;
                message.send_error = None;
                message.tried_again.message = false;
            }
        }
    }
}

/// A message of ours that the timeline still knows by its number in the send queue.
pub(super) struct OnItsWay<'a> {
    number: &'a TransactionId,
    item: TimelineEventItemId,
    /// Why it could not be sent.
    failed: Option<&'a Arc<matrix_sdk::Error>>,
}

pub(super) fn on_their_way(
    items: &Vector<Arc<TimelineItem>>,
) -> impl Iterator<Item = OnItsWay<'_>> {
    items.iter().filter_map(|item| {
        let event = item.as_event()?;
        Some(OnItsWay {
            number: event.transaction_id()?,
            item: event.identifier(),
            failed: failure_of(event),
        })
    })
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::poll::unstable_start::{UnstablePollAnswer, UnstablePollAnswers};
    use matrix_sdk::ruma::user_id;

    use super::*;
    use crate::model::PollInfo;

    /// A poll of ours. The server has it already, and no sync has brought it.
    fn poll(id: &str, body: &str, edited: bool) -> Message {
        Message {
            item: Some(ItemRef::Event(id.to_owned())),
            body: body.to_owned(),
            own: true,
            edited,
            poll: Some(PollInfo::default()),
            ..Message::default()
        }
    }

    fn asks(question: &str) -> New {
        let answers = [UnstablePollAnswer::new("a1", "Here")];
        let answers = UnstablePollAnswers::try_from(answers.to_vec()).unwrap();
        New::Poll {
            fallback: question.to_owned(),
            block: UnstablePollStartContentBlock::new(question, answers),
        }
    }

    /// Both were changed while they waited. The second one was changed again once it was sent, which the
    /// timeline shows by itself.
    #[test]
    fn what_a_poll_was_changed_into_while_it_waited_is_not_laid_over_a_later_change() {
        let polls = ChangedPolls::default();
        let ids = [("1", "$first:localhost"), ("2", "$second:localhost")];
        for (number, _) in ids {
            polls.is_changed(
                &ItemRef::Transaction(number.to_owned()),
                &asks("When?"),
                None,
            );
        }
        let mut messages = [
            poll(ids[0].1, "Where?", false),
            poll(ids[1].1, "Why?", true),
        ];
        let on_their_way = ids.map(|(number, id)| OnItsWay {
            number: number.into(),
            item: TimelineEventItemId::EventId(id.try_into().unwrap()),
            failed: None,
        });
        let (chat, me) = (polls.subscribe(), user_id!("@me:localhost"));
        chat.mark(&mut messages, on_their_way.into_iter(), me, &HashSet::new());
        assert!(messages[0].body.contains("When?") && !messages[0].edited);
        assert_eq!(messages[1].body, "Why?");
        assert!(messages[1].edited);
    }

    /// The poll was refused, and then changed. What the timeline says of it next has the same words.
    #[test]
    fn only_the_failure_from_before_the_change_is_not_shown_any_more() {
        let refused = || Arc::new(matrix_sdk::Error::InsufficientData);
        let (before, later) = (refused(), refused());
        let polls = ChangedPolls::default();
        let item = ItemRef::Transaction("1".to_owned());
        polls.is_changed(&item, &asks("When?"), Some(before.clone()));
        let chat = polls.subscribe();
        for (failure, state) in [(&before, SendState::Sending), (&later, SendState::Failed)] {
            let mut messages = [Message {
                item: Some(item.clone()),
                state: SendState::Failed,
                send_error: Some("no".to_owned()),
                ..poll("$unused:localhost", "Where?", false)
            }];
            let on_its_way = OnItsWay {
                number: "1".into(),
                item: TimelineEventItemId::TransactionId("1".into()),
                failed: Some(failure),
            };
            let me = user_id!("@me:localhost");
            chat.mark(&mut messages, [on_its_way].into_iter(), me, &HashSet::new());
            let [message] = messages;
            assert!(message.body.contains("When?"));
            assert_eq!(message.send_error.is_some(), state == SendState::Failed);
            assert_eq!(message.state, state);
        }
    }

    /// The first poll is changed once more, and so it is not the oldest any more.
    #[test]
    fn of_very_many_changed_polls_the_oldest_change_is_forgotten() {
        let polls = ChangedPolls::default();
        let is_changed = |n: usize, question| {
            polls.is_changed(&ItemRef::Transaction(n.to_string()), &asks(question), None);
        };
        for n in 0..KEPT {
            is_changed(n, "When?");
        }
        is_changed(0, "Why?");
        assert_eq!(polls.0.borrow().len(), KEPT);
        is_changed(KEPT, "When?");
        let kept = polls.0.borrow();
        assert_eq!(kept.len(), KEPT);
        assert!(kept.iter().all(|one| one.number.as_str() != "1"));
        let first = kept.iter().find(|one| one.number.as_str() == "0");
        assert_eq!(first.unwrap().into.question.text, "Why?");
    }
}
