//! What the rest of the worker has of the owner.
//!
//! Whoever has something to tell has an [`Outbox`]. There may be many of them, and they may outlive
//! the session. The session loop has the [`Keeper`]: it alone begins, pauses and ends the sending.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use futures::stream::{self, Stream, StreamExt as _};
use matrix_sdk::{Client, SendOutsideWasm, SyncOutsideWasm};
use matrix_sdk_ui::RoomListService;
use matrix_sdk_ui::room_list_service::State as ListState;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

use super::Input;
use super::gate::{Gate, Shut};
use super::looks::AsksForPeople;
use super::owner::{Clock, Ended, Owner, Timer, Told, moves};
use super::reasons::Reasons;
use super::rules::session::Session;
use crate::matrix::{MatrixEvent, MatrixEventTx, sync_retry};
use crate::reply_guard::TASK_RESTART_BACKOFFS;
use crate::rt::{self, JoinHandle};
use crate::time::{Instant, SystemTime};
use crate::wakers::Woken;

/// What the user is told when the owner has broken down for good.
pub(super) const NOTHING_GOES: &str = if cfg!(target_family = "wasm") {
    "Nothing can be sent any more until this page is loaded again. What waits is kept."
} else {
    "Nothing can be sent any more until matrix-rat is started again. What waits is kept."
};

/// The same for what is not even begun because of that.
pub(in crate::matrix) const BROKEN: &str = if cfg!(target_family = "wasm") {
    "nothing can be sent any more until this page is loaded again"
} else {
    "nothing can be sent any more until matrix-rat is started again"
};

/// How long the owner may take at the end of a session to let go of the store.
const END: Duration = Duration::from_secs(1);

/// For whoever has something to tell the owner, or wants to know whether anything can be sent.
#[derive(Clone)]
pub(in crate::matrix) struct Outbox(pub(super) Arc<Shared>);

pub(super) struct Shared {
    pub(super) gate: Arc<Gate>,
    pub(super) session: watch::Receiver<Session>,
    pub(super) reasons: watch::Receiver<Reasons>,
    /// The way to the owner, and to the user once the owner is gone. `None`: there is none, and none is
    /// missed ([`Outbox::nobody`]).
    pub(super) owner: Option<(UnboundedSender<Told>, MatrixEventTx)>,
    /// For a test that is the owner itself: what [`Outbox::catches_up`] says of it (`None`: nothing,
    /// however long somebody waits).
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) by_hand: Option<Arc<dyn Fn() -> Option<bool> + Send + Sync>>,
}

impl Outbox {
    /// For what is used without a session: all is known, everything may go, and nobody turns a
    /// switch.
    pub(in crate::matrix) fn nobody() -> Self {
        Self::nobody_behind(watch::channel(false).1)
    }

    /// The same behind this write fence.
    pub(in crate::matrix) fn nobody_behind(fence: watch::Receiver<bool>) -> Self {
        let session = watch::channel(Session::of_nobody()).1;
        let reasons = watch::channel(Reasons::default()).1;
        Self::over(Gate::of_nobody(fence), session, reasons, None)
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::arc_with_non_send_sync,
            reason = "the browser runs on one thread, and the client holds JS handles that are not Send, while natively the owner's task shares the gate"
        )
    )]
    fn over(
        gate: Gate,
        session: watch::Receiver<Session>,
        reasons: watch::Receiver<Reasons>,
        owner: Option<(UnboundedSender<Told>, MatrixEventTx)>,
    ) -> Self {
        Self(Arc::new(Shared {
            gate: Arc::new(gate),
            session,
            reasons,
            owner,
            #[cfg(all(test, not(target_family = "wasm")))]
            by_hand: None,
        }))
    }

    /// Tells the owner what happened. (A pause, and that the session is over, are told by the
    /// [`Keeper`].)
    pub(in crate::matrix) fn tell(&self, input: Input) {
        self.send(Told::Input(input));
    }

    /// The user is back, and wants to see it go on: what has failed is tried now, in every room.
    pub(in crate::matrix) fn try_all(&self) {
        self.send(Told::TryAll);
    }

    /// Why nothing can be sent now, in any room. Always as it is at this moment.
    pub(in crate::matrix) fn why_shut(&self) -> Option<Shut> {
        self.0.gate.why_shut()
    }

    /// Why nothing will be sent any more in this session, in words, if that is so. Whoever puts
    /// something into a queue asks this: it would wait there without a word.
    pub(in crate::matrix) fn broken_for_good(&self) -> Option<&'static str> {
        (self.why_shut() == Some(Shut::BrokenForGood)).then_some(BROKEN)
    }

    /// Whether the write fence is up: nothing may be written to the store then.
    pub(in crate::matrix) fn is_fenced(&self) -> bool {
        self.0.gate.is_fenced()
    }

    /// Ends when the write fence is down, maybe at once.
    pub(in crate::matrix) async fn while_fenced(&self) {
        let mut moves = self.moves();
        while self.is_fenced() {
            moves.next().await;
        }
    }

    /// Ends when it is up or was, since this began: maybe at once, and also if it is down again by
    /// the time that anybody looks. What was on its way then is old (see `matrix::fence`).
    pub(in crate::matrix) async fn until_fenced(&self) {
        self.0.gate.fence_from_now().until_so().await;
    }

    /// For whoever waits until something can be sent, or until nothing can be.
    pub(in crate::matrix) fn moves(&self) -> Moves {
        let (fence, shut) = self.0.gate.changed_by();
        let mut session = self.session();
        session.mark_unchanged();
        Moves {
            fence,
            shut,
            session,
        }
    }

    /// Ends once the owner has taken in all that it was told until now, and has looked at the clocks.
    /// After that [`Self::session`] knows of an outage that somebody has just told of, and of a sleep of
    /// the computer that nobody has.
    ///
    /// `false`: the owner has broken down over this, or is gone, and the gate may not say so yet. What is
    /// known of the session is out of date then. While the owner is broken this waits for the next one,
    /// so whoever waits here has to watch the gate as well.
    pub(in crate::matrix) async fn catches_up(&self) -> bool {
        #[cfg(all(test, not(target_family = "wasm")))]
        if let Some(by_hand) = &self.0.by_hand {
            return match by_hand() {
                Some(is_up) => is_up,
                None => std::future::pending().await,
            };
        }
        if self.0.owner.is_none() {
            return true;
        }
        let (waits, is_done) = oneshot::channel();
        self.send(Told::CatchUp(waits));
        is_done.await.is_ok()
    }

    /// What is known of the session, for whoever sends something past the queues.
    pub(in crate::matrix) fn session(&self) -> watch::Receiver<Session> {
        self.0.session.clone()
    }

    fn send(&self, told: Told) {
        if let Some((owner, _)) = &self.0.owner
            && owner.send(told).is_err()
        {
            self.is_broken_for_good();
        }
    }

    /// The owner is gone, and the session is not over: from now on nothing goes. That is told once.
    fn is_broken_for_good(&self) {
        if self.0.gate.breaks_for_good()
            && let Some((_, events)) = &self.0.owner
        {
            let _ = events.send(MatrixEvent::ActionFailed(NOTHING_GOES.to_owned()));
        }
    }
}

/// What may change the answer of [`Outbox::why_shut`], and what is known of the session. Made before
/// that is asked, it misses nothing that happens after.
pub(in crate::matrix) struct Moves {
    fence: watch::Receiver<bool>,
    shut: watch::Receiver<Option<Shut>>,
    session: watch::Receiver<Session>,
}

impl Moves {
    /// Ends when one of them has changed since this last ended.
    pub(in crate::matrix) async fn next(&mut self) {
        tokio::select! {
            () = moves(&mut self.fence) => {}
            () = moves(&mut self.shut) => {}
            () = moves(&mut self.session) => {}
        }
    }

    /// Ends when the gate is shut, if it was open as this was made: whatever moves it next has shut it,
    /// also if it is open again by the time that anybody looks. Says whether that was the fence.
    pub(in crate::matrix) async fn shuts(&mut self) -> bool {
        tokio::select! {
            biased;
            () = moves(&mut self.fence) => true,
            () = moves(&mut self.shut) => false,
        }
    }
}

/// How the owner goes about it.
pub(in crate::matrix) struct Manner {
    /// How long a room waits for the sync, and for the room list.
    pub(in crate::matrix) patience: Duration,
    /// How long a room waits after a failure, by the failures in a row there.
    pub(in crate::matrix) pauses: &'static [Duration],
    pub(super) restarts: &'static [Duration],
    pub(super) clock: Clock,
}

impl Manner {
    pub(in crate::matrix) fn new(patience: Duration, pauses: &'static [Duration]) -> Self {
        Self {
            patience,
            pauses,
            restarts: &TASK_RESTART_BACKOFFS,
            clock: Arc::new(|| (Instant::now(), SystemTime::now())),
        }
    }
}

/// Whether the room list is up to date, now and each time that changes: for [`Keeper::begin`].
pub(in crate::matrix) fn is_up_to_date(
    list: &RoomListService,
) -> impl Stream<Item = bool> + Unpin + use<> {
    let is_so = |state| matches!(state, ListState::Running);
    let mut states = list.state();
    let now = is_so(states.next_now());
    stream::iter([now]).chain(Woken::new(states).map(is_so))
}

/// The session loop's part. Once it is dropped nothing goes any more, whatever the loop came to.
pub(in crate::matrix) struct Keeper {
    outbox: Outbox,
    manner: Manner,
    fence: watch::Receiver<bool>,
    timer: Timer,
    /// Until the owner begins: what it is told, and where it tells of the session and of the rooms.
    waiting: Option<Waits>,
    task: Option<JoinHandle<()>>,
}

type Waits = (
    UnboundedReceiver<Told>,
    watch::Sender<Session>,
    watch::Sender<Reasons>,
);

impl Keeper {
    /// For the session of `client`. All rooms are off from now on, and stay off until
    /// [`Self::begin`]. What is told before that waits. `fence` says whether the write fence is up.
    pub(in crate::matrix) async fn new(
        client: Client,
        fence: watch::Receiver<bool>,
        events: MatrixEventTx,
        manner: Manner,
    ) -> Self {
        let (told, waits) = unbounded_channel();
        let now = (manner.clock)().0;
        let (session, sees) = watch::channel(Session::new(now, manner.patience));
        let (reasons, hears) = watch::channel(Reasons::default());
        let gate = Gate::new(client, fence.clone()).await;
        Self {
            outbox: Outbox::over(gate, sees, hears, Some((told, events))),
            manner,
            fence,
            timer: Timer::default(),
            waiting: Some((waits, session, reasons)),
            task: None,
        }
    }

    pub(in crate::matrix) fn outbox(&self) -> Outbox {
        self.outbox.clone()
    }

    /// The owner begins. Not before what waited from an earlier session has been taken out of the
    /// queues, where it is: it would be sent and come back as a draft, too. `lists` says whether the
    /// room list is up to date, now and each time that changes.
    pub(in crate::matrix) fn begin<People, Lists, List>(
        &mut self,
        client: Client,
        people: People,
        lists: Lists,
    ) where
        People: AsksForPeople,
        Lists: Fn() -> List + SendOutsideWasm + SyncOutsideWasm + 'static,
        List: Stream<Item = bool> + Unpin + SendOutsideWasm + 'static,
    {
        let Some((told, session, reasons)) = self.waiting.take() else {
            return;
        };
        let gate = self.outbox.0.gate.clone();
        let owner = Owner {
            client,
            gate,
            people,
            lists,
            fence: self.fence.clone(),
            session,
            reasons,
            timer: self.timer.clone(),
            clock: self.manner.clock.clone(),
            patience: self.manner.patience,
            pauses: self.manner.pauses,
            restarts: self.manner.restarts,
        };
        let outbox = self.outbox.clone();
        self.task = Some(rt::spawn(async move {
            if owner.run(told).await == Ended::Broken {
                outbox.is_broken_for_good();
            }
        }));
    }

    /// Nothing goes from now on. It waits for nobody, so a page that is about to be frozen can do it.
    pub(in crate::matrix) fn pause(&self) {
        // That it is overdue after the pause says nothing about a sleep.
        self.wakes_at(None);
        self.outbox.0.gate.pause();
        self.outbox.tell(Input::Paused);
    }

    /// It goes on. (If it was not paused there is nothing to go on with.)
    pub(in crate::matrix) fn resume(&self) {
        if let Some(number) = self.outbox.0.gate.pause_number() {
            self.outbox.send(Told::Resumed(number));
        }
    }

    /// When the session loop's next timer is due, if it has one. If that is long past when the owner
    /// hears of something, the computer slept. (So there must be none while the fence is up.)
    pub(in crate::matrix) fn wakes_at(&self, due: Option<Instant>) {
        *self.timer.lock().unwrap_or_else(PoisonError::into_inner) = due;
    }

    /// The timer of the session loop that was set for `due` comes now. If that is much too late the
    /// computer slept, and perhaps nothing has happened since that the owner would hear of.
    pub(in crate::matrix) fn timer_comes(&self, due: Option<Instant>) {
        let now = (self.manner.clock)().0;
        if let Some(due) = due.filter(|due| sync_retry::slept(*due, now)) {
            self.outbox.send(Told::Overdue(due));
        }
    }

    /// The session is over. Nothing goes from now on, and once this is done the owner has let go of
    /// the store.
    pub(in crate::matrix) async fn end(&mut self) {
        self.outbox.0.gate.ends();
        self.outbox.tell(Input::Over);
        let Some(mut task) = self.task.take() else {
            return;
        };
        if cfg!(target_family = "wasm") {
            // The page may have no time to wait, and there nobody waits for the files to be closed.
            task.abort();
            return;
        }
        if rt::timeout(END, &mut task).await.is_err() {
            tracing::warn!("the owner of the send queues does not end by itself");
            task.abort();
            let _ = rt::timeout(END, task).await;
        }
    }

    /// Something that nobody has thought of.
    #[cfg(test)]
    pub(super) async fn loses_its_owner(&mut self) {
        let task = self.task.take().unwrap();
        task.abort();
        let _ = task.await;
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.outbox.0.gate.ends();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
