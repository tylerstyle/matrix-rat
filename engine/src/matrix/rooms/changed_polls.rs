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

use std::collections::{BTreeMap, HashSet};

use matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartContentBlock;
use matrix_sdk::ruma::{OwnedTransactionId, OwnedUserId, UserId};
use matrix_sdk::send_queue::SendHandle;
use matrix_sdk_ui::timeline::TimelineEventItemId;
use tokio::sync::watch;

use super::to_send::New;
use crate::logsafe;
use crate::matrix::convert;
use crate::model::{ItemRef, Message};

/// (No `Debug` on purpose: it holds what was asked.)
type Polls = BTreeMap<OwnedTransactionId, UnstablePollStartContentBlock>;

#[derive(Clone, Default)]
pub(super) struct ChangedPolls(watch::Sender<Polls>);

/// What an open timeline knows of [`ChangedPolls`].
pub(super) struct ChangedPollsRx(watch::Receiver<Polls>);

impl ChangedPolls {
    /// `item` says `new` in the send queue from now on, where `handle` leads to it. `failed`: the chat shows
    /// it as one that could not be sent. (What is not a poll is left to the timeline.)
    pub(super) async fn is_changed(
        &self,
        item: &ItemRef,
        new: &New,
        handle: &SendHandle,
        failed: bool,
    ) {
        let (ItemRef::Transaction(number), New::Poll { block, .. }) = (item, new) else {
            return;
        };
        self.0.send_modify(|polls| {
            polls.insert(number.as_str().into(), block.clone());
        });
        // With the change the queue has forgotten that it was refused. The timeline hears of that only so.
        if failed && let Err(err) = handle.unwedge().await {
            tracing::warn!(why = %logsafe::kind(&err), "a changed poll is still shown as not sent");
        }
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

    /// Has those of the `messages` say what they were changed into that are still on their way. `numbers`:
    /// what the timeline shows of what is on its way, and its number in the send queue.
    pub(super) fn mark<'a>(
        &self,
        messages: &mut [Message],
        numbers: impl Iterator<Item = (OwnedTransactionId, TimelineEventItemId)> + 'a,
        own: &UserId,
        ignored: &HashSet<OwnedUserId>,
    ) {
        let polls = self.0.borrow();
        if polls.is_empty() {
            return;
        }
        for (number, item) in numbers {
            let Some(new) = polls.get(&number) else {
                continue;
            };
            let item = match item {
                TimelineEventItemId::EventId(id) => ItemRef::Event(id.to_string()),
                TimelineEventItemId::TransactionId(id) => ItemRef::Transaction(id.to_string()),
            };
            let is_it = |message: &&mut Message| message.item.as_ref() == Some(&item);
            // (Once it was sent it can be changed again before a sync brings it. That the timeline shows.)
            if let Some(message) = messages.iter_mut().find(is_it).filter(|it| !it.edited) {
                convert::lay_poll_over(message, new.clone(), own, ignored);
            }
        }
    }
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

    /// Both were changed while they waited. The second one was changed again once it was sent, which the
    /// timeline shows by itself.
    #[test]
    fn what_a_poll_was_changed_into_while_it_waited_is_not_laid_over_a_later_change() {
        let answers = [UnstablePollAnswer::new("a1", "Here")];
        let answers = UnstablePollAnswers::try_from(answers.to_vec()).unwrap();
        let block = UnstablePollStartContentBlock::new("When?", answers);
        let polls = ChangedPolls::default();
        let ids = [("1", "$first:localhost"), ("2", "$second:localhost")];
        polls.0.send_modify(|polls| {
            polls.extend(ids.map(|(number, _)| (number.into(), block.clone())));
        });
        let mut messages = [
            poll(ids[0].1, "Where?", false),
            poll(ids[1].1, "Why?", true),
        ];
        let numbers = ids.map(|(number, id)| {
            let id = TimelineEventItemId::EventId(id.try_into().unwrap());
            (number.into(), id)
        });
        let me = user_id!("@me:localhost");
        let chat = polls.subscribe();
        chat.mark(&mut messages, numbers.into_iter(), me, &HashSet::new());
        assert!(messages[0].body.contains("When?") && !messages[0].edited);
        assert_eq!(messages[1].body, "Why?");
        assert!(messages[1].edited);
    }
}
