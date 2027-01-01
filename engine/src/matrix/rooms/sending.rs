//! The commands that send something in a room: texts and changes of them, files, stickers, polls
//! and votes. Each becomes a piece in the lane of its room ([`crate::matrix::lanes`]), so that all
//! of it goes out in the order it was written in.
//!
//! A piece needs a timeline, and the room or the thread may not be open yet. Its place in the lane
//! is taken all the same, and it waits for the timeline there ([`Timelines::enter_lane`]).
//!
//! What a message holds is made in [`super::to_send`], and files are made ready in
//! [`crate::matrix::upload`]. The end of a poll goes past all this (see [`super::polls`]).

use std::sync::Arc;

use anyhow::{Result, anyhow};
use matrix_sdk::SendOutsideWasm;
use matrix_sdk::ruma::EventId;
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk_ui::timeline::Timeline;
use tokio::sync::oneshot;

use super::changed_polls::ChangedPolls;
use super::{
    NOT_IN_THIS_ROOM, Parked, Timelines, content_without_relation, is_joined, noted, to_send,
};
use crate::format::Outgoing;
use crate::logsafe;
use crate::matrix::lanes::{Answer, Rest, Turn, Why};
use crate::matrix::reason::explain_any;
use crate::matrix::waited::Which;
use crate::matrix::{MatrixEvent, NotedEdit, STOPPED, SdkResult, threads, upload};
use crate::model::ItemRef;

/// The timeline that something in a lane is sent through.
enum Wanted {
    Here(Arc<Timeline>),
    /// It is being built. (Dropped only at the end of the session.)
    Opening(oneshot::Receiver<Result<Arc<Timeline>, String>>),
}

impl Timelines {
    /// A text, the answer to the message `reply_to` if there is one.
    pub(super) fn send_text(
        &mut self,
        send: u64,
        room_id: &str,
        message: Outgoing,
        reply_to: Option<String>,
    ) {
        // Answered either way: until the send queue holds the message, its text is still
        // the draft of its conversation (`App::draft_not_sent`).
        let answer = Answer::new(self.events.clone(), move |why| match why {
            Why::Stopped => MatrixEvent::TextNotSent {
                send,
                reason: STOPPED.to_owned(),
            },
            Why::Unsure => MatrixEvent::TextUnsure(send),
            Why::Because(why) => MatrixEvent::TextNotSent {
                send,
                reason: format!("Could not send: {why}"),
            },
        });
        let thread = self.thread.clone();
        self.in_lane(
            room_id,
            answer,
            move |mut turn, timeline, mut answer| async move {
                let (thread, reply_to) = (thread.as_deref(), reply_to.as_deref());
                let made = to_send::message(&timeline, thread, &message, reply_to);
                let queued = match turn.load("the message you answer", made).await {
                    Some(Ok(message)) => {
                        let queue = timeline.send(message.into());
                        turn.write(timeline.room(), &mut answer, queue)
                            .await
                            .map(|queued| queued.sdk())
                    }
                    Some(Err(err)) => Some(Err(err)),
                    None => None,
                };
                match queued {
                    Some(Ok(_)) => answer.give(MatrixEvent::TextQueued(send)),
                    Some(Err(err)) => {
                        tracing::warn!(why = %logsafe::kind_any(&err), "could not send");
                        answer.refuse(explain_any(&err));
                    }
                    None => {}
                }
            },
        );
    }

    /// Changes a text of ours into `message`. Answered either way: until the send queue holds it,
    /// the app keeps what was written (`App::hand_edit`).
    pub(super) fn edit_text(&mut self, send: u64, room_id: &str, item: ItemRef, message: Outgoing) {
        let new = content_without_relation(&message).map(to_send::New::Message);
        self.edit(room_id, self.told_of_edit(send), Some(send), item, new);
    }

    /// Tells what becomes of `edits`, which were noted beside the send queue in a session before this
    /// one. The app has the words of each, and hears an answer for each.
    pub(super) fn watch_edits(&self, edits: Vec<NotedEdit>) {
        for edit in edits {
            let send = edit.send;
            let mut answer = self.told_of_edit(send);
            match noted::Beside::of(edit) {
                Some(beside) => self.noted.add_again(beside, send, answer),
                None => answer.not_sent(Why::Unsure),
            }
        }
    }

    /// The answer for the change `send` of a text.
    fn told_of_edit(&self, send: u64) -> Answer {
        Answer::new(self.events.clone(), move |why| match why {
            Why::Stopped => MatrixEvent::EditNotSent {
                send,
                reason: STOPPED.to_owned(),
            },
            Why::Unsure => MatrixEvent::EditUnsure(send),
            Why::Because(why) => MatrixEvent::EditNotSent {
                send,
                reason: format!("Could not edit: {why}"),
            },
        })
    }

    /// Changes a poll of ours into `new`, which has its words for clients that know no polls, too.
    pub(super) fn edit_poll(
        &mut self,
        room_id: &str,
        item: ItemRef,
        new: Result<(UnstablePollStartContentBlock, String)>,
    ) {
        let new = new.map(|(block, fallback)| to_send::New::Poll { fallback, block });
        let answer = self.told_alone("Could not edit poll", "your change of the poll");
        self.edit(room_id, answer, None, item, new);
    }

    /// Changes `item`, a message of ours, into `new`. `answer` says why it is not sent. `send` is the
    /// number of the change, if the app keeps what was written until it is with the send queue.
    fn edit(
        &mut self,
        room_id: &str,
        answer: Answer,
        send: Option<u64>,
        item: ItemRef,
        new: Result<to_send::New>,
    ) {
        let new = match new {
            Ok(new) => new,
            Err(err) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "a change cannot be sent");
                return answer.refuse(explain_any(&err));
            }
        };
        let (went, noted, events) = (self.went.clone(), self.noted.clone(), self.events.clone());
        let polls = self.changed_polls.clone();
        self.in_lane_shown(
            room_id,
            answer,
            move |mut turn, timeline, mut answer| async move {
                let changed =
                    change(&mut turn, &timeline, &went, &polls, &mut answer, &item, new).await;
                if matches!(changed, Some(Ok(_))) {
                    noted.is_over(&item);
                }
                match (changed, send) {
                    (Some(Ok(Some(beside))), send) => {
                        if let Some(send) = send {
                            let _ = events.send(MatrixEvent::EditNoted(beside.named(send)));
                        }
                        noted.add(beside, send, answer);
                    }
                    (Some(Ok(None)), Some(send)) => answer.give(MatrixEvent::EditQueued(send)),
                    (changed, _) => tell_alone(changed.map(|done| done.map(|_| ())), answer),
                }
            },
        );
    }

    /// Files, and the text that goes with them.
    pub(super) fn send_files(&mut self, room_id: &str, sent: upload::Sent) {
        let noted = sent.noted.clone();
        let batch = self.uploads.batch(sent);
        let (rest, answer) = (batch.rest.clone(), batch.answer());
        let work = |turn, timeline, answer| batch.run(turn, timeline, answer);
        if let Some(refused) = self.enter_lane(None, room_id, rest, answer, work) {
            // The app is told once their notes are gone.
            match noted {
                Some(noted) => {
                    let forgets = async move { noted.forget_all().await };
                    self.uploads.once_forgotten(forgets, refused);
                }
                None => drop(refused),
            }
        }
    }

    pub(super) fn send_sticker(&mut self, room_id: &str, sticker: Result<StickerEventContent>) {
        let words = ("Could not send sticker", "the sticker");
        self.alone_in_lane(None, room_id, words, sticker.map(Into::into));
    }

    /// Starts a poll, with its words for clients that know none.
    pub(super) fn start_poll(
        &mut self,
        room_id: &str,
        poll: Result<(UnstablePollStartContentBlock, String)>,
    ) {
        let poll = poll.map(|(block, fallback)| {
            let poll = NewUnstablePollStartEventContent::plain_text(fallback, block);
            UnstablePollStartEventContent::New(poll).into()
        });
        let words = ("Could not start poll", "the poll");
        self.alone_in_lane(None, room_id, words, poll);
    }

    pub(super) fn vote(&mut self, room_id: &str, poll: &str, answers: Vec<String>) {
        let vote = EventId::parse(poll)
            .map(|poll| UnstablePollResponseEventContent::new(answers, poll).into())
            .map_err(|_| anyhow!("invalid poll event id"));
        let shown = self.shown_detached(room_id);
        self.alone_in_lane(shown, room_id, ("Could not vote", "your vote"), vote);
    }

    /// Sends something in the room `room_id`, through its live timeline (or the one of the thread
    /// a command is being handled for): `work` runs when everything that was sent there before it
    /// is in the send queue, and the timeline is there. It gives `answer`, which says why if it
    /// does not get to run.
    pub(super) fn in_lane<F, Fut>(&mut self, room_id: &str, answer: Answer, work: F)
    where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        self.in_lane_through(None, room_id, answer, work);
    }

    /// [`Self::in_lane`], through the timeline the user looks at (see [`Self::shown_detached`]).
    fn in_lane_shown<F, Fut>(&mut self, room_id: &str, answer: Answer, work: F)
    where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        self.in_lane_through(self.shown_detached(room_id), room_id, answer, work);
    }

    fn in_lane_through<F, Fut>(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        answer: Answer,
        work: F,
    ) where
        F: FnOnce(Turn, Arc<Timeline>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        let refused = self.enter_lane(
            detached,
            room_id,
            Rest::of(1),
            answer,
            move |turn, timeline, answer| async move {
                match timeline {
                    Ok(timeline) => work(turn, timeline, answer).await,
                    Err(why) => answer.refuse(why),
                }
            },
        );
        // It says why, as it goes.
        drop(refused);
    }

    /// Puts `work` into the lane of the room `room_id`. It gets the timeline `detached`, or the
    /// live one (or the thread's, see [`Self::in_lane`]) once that is there, or why it is not.
    /// `answer` comes back at once if the room takes nothing, and says why.
    fn enter_lane<F, Fut>(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        rest: Rest,
        mut answer: Answer,
        work: F,
    ) -> Option<Answer>
    where
        F: FnOnce(Turn, Result<Arc<Timeline>, String>, Answer) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        // All asked before a timeline is opened for something that is not sent then.
        let room = match self.room(room_id) {
            Ok(room) if is_joined(&room, &self.left) => room.room_id().to_owned(),
            Ok(_) => {
                answer.not_sent(Why::Because(NOT_IN_THIS_ROOM.to_owned()));
                return Some(answer);
            }
            Err(err) => {
                answer.not_sent(Why::Because(explain_any(&err)));
                return Some(answer);
            }
        };
        if let Some(why) = self.lanes.refuses(&room) {
            answer.not_sent(why);
            return Some(answer);
        }
        let root = self.thread.clone();
        let key = threads::key(room_id, root.as_deref());
        let timeline = match detached.or_else(|| self.cached(&key)) {
            Some(timeline) => Wanted::Here(timeline),
            None => {
                let (opens, opened) = oneshot::channel();
                self.park(room_id, key, Parked::Piece(opens));
                Wanted::Opening(opened)
            }
        };
        self.lanes.push(
            &room,
            root,
            rest,
            answer,
            move |mut turn, answer| async move {
                let timeline = match timeline {
                    Wanted::Here(timeline) => Ok(timeline),
                    Wanted::Opening(opened) => match turn.ready(opened).await {
                        Some(Ok(opened)) => opened,
                        // The session stopped, which the answer says.
                        Some(Err(_)) | None => return,
                    },
                };
                work(turn, timeline, answer).await;
            },
        );
        None
    }

    /// Puts `content`, which has no text to give back, into the lane of the room `room_id`: through
    /// the timeline `detached`, or the live one. The words are those of [`Self::told_alone`].
    fn alone_in_lane(
        &mut self,
        detached: Option<Arc<Timeline>>,
        room_id: &str,
        (failed, what): (&'static str, &'static str),
        content: Result<AnyMessageLikeEventContent>,
    ) {
        let answer = self.told_alone(failed, what);
        let content = match content {
            Ok(content) => content,
            Err(err) => return answer.refuse(explain_any(&err)),
        };
        self.in_lane_through(
            detached,
            room_id,
            answer,
            move |mut turn, timeline, mut answer| async move {
                let queue = timeline.send(content);
                let queued = turn.write(timeline.room(), &mut answer, queue).await;
                tell_alone(queued.map(|queued| queued.sdk().map(|_| ())), answer);
            },
        );
    }

    /// Told once everything that was sent in the room `room_id` until now is in the send queue, or
    /// will not be. (Dropped where that cannot be said: the session stopped, or too much waits.)
    pub(super) fn all_queued_so_far(&self, room_id: &str) -> oneshot::Receiver<()> {
        let (tell, told) = oneshot::channel();
        if let Ok(room) = self.room(room_id) {
            let nothing = Answer::elsewhere(self.events.clone());
            self.lanes.push(
                room.room_id(),
                None,
                Rest::of(0),
                nothing,
                move |_turn, _answer| async move {
                    let _ = tell.send(());
                },
            );
        }
        told
    }

    /// The answer of something that has no text to give back. `failed` begins what is said if it
    /// is not sent ("Could not vote"), `what` names it ("your vote").
    fn told_alone(&self, failed: &'static str, what: &'static str) -> Answer {
        Answer::new(self.events.clone(), move |why| match why {
            Why::Stopped => MatrixEvent::NotSent(format!(
                "{failed}: the connection stopped before it was sent"
            )),
            Why::Unsure => MatrixEvent::AloneUnsure(what),
            Why::Because(why) => MatrixEvent::ActionFailed(format!("{failed}: {why}")),
        })
        .alone()
    }

    /// Whether something is on its way in `which` rooms that the app does not know of: a sticker,
    /// a poll or a vote that waits for its turn, or what needs none ([`super::beside`]).
    pub(in crate::matrix) fn alone_waits(&self, which: &Which) -> bool {
        self.lanes.alone_waits(|room| which.has(room)) || self.beside.waits(which)
    }
}

/// Changes `item`, a message of ours that `timeline` shows, into `new`: in the send queue where it
/// waits there still, else with a message about it. If it is only noted beside the queue this says
/// where. `None` if the session stopped before that was done, which `answer` says.
async fn change(
    turn: &mut Turn,
    timeline: &Timeline,
    went: &to_send::Went,
    polls: &ChangedPolls,
    answer: &mut Answer,
    item: &ItemRef,
    new: to_send::New,
) -> Option<Result<Option<noted::Beside>>> {
    let mut gone = false;
    loop {
        let made = to_send::change(timeline, went, item, new.clone(), gone);
        let written = match turn.load("the message you changed", made).await? {
            Ok(to_send::Change::Sent(change)) => {
                let queue = timeline.send(change);
                let queued = turn.write(timeline.room(), answer, queue).await?;
                return Some(queued.sdk().map(|_| None));
            }
            Ok(to_send::Change::Waits {
                handle,
                content,
                failed,
            }) => {
                let writes = async {
                    let written = handle.edit(content).await;
                    if matches!(written, Ok(true)) {
                        polls.is_changed(item, &new, &handle, failed).await;
                    }
                    let beside = match item {
                        ItemRef::Transaction(number) if matches!(written, Ok(true)) => {
                            noted::beside(timeline.room(), number.as_str().into()).await
                        }
                        ItemRef::Transaction(_) | ItemRef::Event(_) => None,
                    };
                    (written, beside)
                };
                turn.write(timeline.room(), answer, writes).await?
            }
            Err(err) => return Some(Err(err)),
        };
        let (written, beside) = written;
        match written.sdk() {
            Ok(true) => return Some(Ok(beside)),
            // It went out in the meantime, and so the change was not written.
            Ok(false) => {
                answer.nothing_written();
                gone = true;
            }
            Err(err) => return Some(Err(err)),
        }
    }
}

/// Answers for something that has no text to give back ([`Timelines::told_alone`]): nothing if it
/// is `queued`.
fn tell_alone(queued: Option<Result<()>>, answer: Answer) {
    match queued {
        Some(Ok(())) => answer.done(),
        Some(Err(err)) => {
            tracing::warn!(why = %logsafe::kind_any(&err), "could not send");
            answer.refuse(explain_any(&err));
        }
        // The answer knows.
        None => {}
    }
}
