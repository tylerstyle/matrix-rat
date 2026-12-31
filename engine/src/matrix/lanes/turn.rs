//! What a piece may do when it is the first in its lane: ask the server for what it needs, which
//! can be given up, and write into the send queue, which cannot.

use std::future::Future;
use std::time::Duration;

use anyhow::{Result, anyhow};
use matrix_sdk::Room;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use tokio::sync::watch;

use super::{Answer, Lanes, Limits, Rest, Step, Why};
use crate::matrix::rooms;
use crate::rt;
use crate::time::Instant;

/// What a piece can do once it is the first in its lane. Whatever waits here ends with the
/// session, or when the user has taken out all that was to be sent, and then the piece has nothing
/// more to do: its answer is right as it is.
pub(in crate::matrix) struct Turn {
    lanes: Lanes,
    room: OwnedRoomId,
    rest: Rest,
    stopped: watch::Receiver<bool>,
    /// What is left of [`Limits::original`].
    loads_for: Duration,
}

impl Turn {
    /// The turn of the first piece in the lane of `room`.
    pub(super) fn new(lanes: &Lanes, room: &RoomId, rest: Rest) -> Self {
        Self {
            stopped: lanes.shared.stopped.subscribe(),
            lanes: lanes.clone(),
            room: room.to_owned(),
            rest,
            loads_for: lanes.limits.original,
        }
    }

    pub(in crate::matrix) fn limits(&self) -> Limits {
        self.lanes.limits
    }

    /// What it waits for from here on, for the user.
    pub(in crate::matrix) fn at(&self, step: Step) {
        self.lanes.first(&self.room, |first| first.step = step);
    }

    /// One message of it is with the send queue, or will not be sent, and the others wait on.
    pub(in crate::matrix) fn one_done(&self) {
        self.lanes.first(&self.room, |first| first.rest.less());
    }

    /// Does `work`, which sends nothing and may be given up. `None` if the session has stopped, or
    /// if nothing is left to be sent.
    pub(in crate::matrix) async fn ready<T>(&mut self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = has_stopped(&mut self.stopped) => None,
            () = self.rest.none_left() => None,
            made = work => Some(made),
        }
    }

    /// Does `work` for what was sent, or was not, also if nothing is left. `None` if the session has
    /// stopped.
    pub(in crate::matrix) async fn unless_stopped<T>(
        &mut self,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::select! {
            biased;
            () = has_stopped(&mut self.stopped) => None,
            made = work => Some(made),
        }
    }

    /// [`Self::ready`] for `work` that may have to ask the server for the message that is
    /// answered or changed. It fails if that takes longer than [`Limits::original`], all of it in
    /// this turn together: `what` could not be loaded then.
    pub(in crate::matrix) async fn load<T>(
        &mut self,
        what: &'static str,
        work: impl Future<Output = Result<T>>,
    ) -> Option<Result<T>> {
        self.at(Step::Loading(what));
        let started = Instant::now();
        let made = self.ready(rt::timeout(self.loads_for, work)).await;
        self.loads_for = self.loads_for.saturating_sub(started.elapsed());
        made.map(|made| made.unwrap_or_else(|_| Err(anyhow!("{what} could not be loaded in time"))))
    }

    /// Does `work`, which puts something into the send queue of `room`, as soon as that may be.
    /// `None` if it may not, or if the session has stopped and it took too long: `answer` says so
    /// then.
    pub(in crate::matrix) async fn write<T>(
        &mut self,
        room: &Room,
        answer: &mut Answer,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        self.may_write(room).await?;
        self.at(Step::Writing);
        if !rooms::is_joined(room, &self.lanes.left) {
            let why = rooms::NOT_IN_THIS_ROOM;
            answer.not_sent(Why::Because(why.to_owned()));
            return None;
        }
        answer.not_sent(Why::Unsure);
        let long = self.lanes.limits.stop;
        let too_long = async {
            has_stopped(&mut self.stopped).await;
            rt::sleep(long).await;
        };
        tokio::select! {
            biased;
            done = work => Some(done),
            () = too_long => {
                tracing::warn!("the store took too long for something that was being sent");
                None
            }
        }
    }

    /// Waits until something may go into the send queue of `room`: the worker may write, and nobody
    /// holds the store of the queue. `None` as in [`Self::ready`]. (For whom it is encrypted is seen
    /// to when it goes out: `outbox`. That happens after an outage. That the room was encrypted a
    /// moment ago is seen to here, for each message: `late_members::since_encrypted`.)
    ///
    /// The deletion of a message that was on its way holds that store for as long as the server
    /// takes to answer, minutes maybe. Whoever waited for it in the middle of writing could not be
    /// given up any more, so it is waited for here. A deletion that begins between this and the
    /// write still gets in between: that is what [`Limits::stop`] bounds.
    async fn may_write(&mut self, room: &Room) -> Option<()> {
        let lanes = self.lanes.clone();
        let here = self.room.clone();
        let at = |step| lanes.first(&here, |first| first.step = step);
        loop {
            // Raced only against the end of the session and against nothing being left of the piece,
            // and both drop it: a read of the store that is left half done would hold up everybody
            // else.
            self.ready(async {
                at(Step::Fence);
                lanes.outbox.while_fenced().await;
                at(Step::Earlier);
                #[cfg(test)]
                lanes.may_be_held().await;
                // It only reads, once it has the store. (A queue that is opened for the first
                // time in a session also sees to the deletions that wait in it. The timeline
                // has opened this one before. And what goes wrong here goes wrong with the
                // message, too, and is told there.)
                let _ = room.send_queue().subscribe().await;
                lanes.late_members.see_to_if_encrypted(room).await;
            })
            .await?;
            // Nothing is waited for from here to the write.
            if *self.stopped.borrow() {
                return None;
            }
            if !lanes.outbox.is_fenced() {
                return Some(());
            }
        }
    }
}

async fn has_stopped(stopped: &mut watch::Receiver<bool>) {
    // (An error is that the lanes are gone, and with them the session.)
    let _ = stopped.wait_for(|stopped| *stopped).await;
}
