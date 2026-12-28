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
use tokio::sync::watch;

use super::Input;
use super::gate::{Gate, Shut};
use super::looks::AsksForPeople;
use super::owner::{Clock, Ended, Owner, Timer, Told};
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

/// How long the owner may take at the end of a session to let go of the store.
const END: Duration = Duration::from_secs(1);

/// For whoever has something to tell the owner, or wants to know whether anything can be sent.
#[derive(Clone)]
pub(in crate::matrix) struct Outbox(Arc<Shared>);

struct Shared {
    gate: Arc<Gate>,
    told: UnboundedSender<Told>,
    session: watch::Receiver<Session>,
    events: MatrixEventTx,
}

impl Outbox {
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

    /// What is known of the session, for whoever sends something past the queues.
    pub(in crate::matrix) fn session(&self) -> watch::Receiver<Session> {
        self.0.session.clone()
    }

    fn send(&self, told: Told) {
        if self.0.told.send(told).is_err() {
            self.is_broken_for_good();
        }
    }

    /// The owner is gone, and the session is not over: from now on nothing goes. That is told once.
    fn is_broken_for_good(&self) {
        if self.0.gate.breaks_for_good() {
            let notice = MatrixEvent::ActionFailed(NOTHING_GOES.to_owned());
            let _ = self.0.events.send(notice);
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
    /// See [`Self::that_only_notes`].
    pub(super) only_notes: bool,
}

impl Manner {
    pub(in crate::matrix) fn new(patience: Duration, pauses: &'static [Duration]) -> Self {
        Self {
            patience,
            pauses,
            restarts: &TASK_RESTART_BACKOFFS,
            clock: Arc::new(|| (Instant::now(), SystemTime::now())),
            only_notes: false,
        }
    }

    /// The owner turns no switch, and notes only what it would do ([`Gate::that_only_notes`]).
    pub(in crate::matrix) fn that_only_notes(self) -> Self {
        Self {
            only_notes: true,
            ..self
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
    /// Until the owner begins: what it is told, and where it tells of the session.
    waiting: Option<(UnboundedReceiver<Told>, watch::Sender<Session>)>,
    task: Option<JoinHandle<()>>,
}

impl Keeper {
    /// For the session of `client`. All rooms are off from now on, and stay off until
    /// [`Self::begin`]. What is told before that waits. `fence` says whether the write fence is up.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::arc_with_non_send_sync,
            reason = "the browser runs on one thread, and the client holds JS handles that are not Send, while natively the owner's task shares the gate"
        )
    )]
    pub(in crate::matrix) async fn new(
        client: Client,
        fence: watch::Receiver<bool>,
        events: MatrixEventTx,
        manner: Manner,
    ) -> Self {
        let (told, waits) = unbounded_channel();
        let now = (manner.clock)().0;
        let (session, sees) = watch::channel(Session::new(now, manner.patience));
        let gate = if manner.only_notes {
            Gate::that_only_notes(client, fence.clone())
        } else {
            Gate::new(client, fence.clone()).await
        };
        let gate = Arc::new(gate);
        Self {
            outbox: Outbox(Arc::new(Shared {
                gate,
                told,
                session: sees,
                events,
            })),
            manner,
            fence,
            timer: Timer::default(),
            waiting: Some((waits, session)),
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
        let Some((told, session)) = self.waiting.take() else {
            return;
        };
        let gate = self.outbox.0.gate.clone();
        gate.begin();
        let owner = Owner {
            client,
            gate,
            people,
            lists,
            fence: self.fence.clone(),
            session,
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
