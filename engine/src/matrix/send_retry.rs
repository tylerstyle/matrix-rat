//! A room's send queue that a passing failure stopped is started again.
//!
//! On a 5xx, a 429 or a lost connection the SDK keeps the message and stops that room's
//! queue. Only the sync coming back after it was down, a nudge, or the user's Enter on
//! the message started it again; while the sync answered all along, the message stayed
//! "not sent" until the user did something. Here the room's queue is started again after
//! a pause that grows with each failure in a row in that room (5 s up to a minute), once
//! a sync has answered since the failure: a server that answers no sync takes no message
//! either, and when its sync is back the session loop starts every queue again anyway.
//!
//! The task only says which rooms are due ([`Due`]): the session loop has their queues
//! started, and not while it is paused or fenced (a frozen tab's worker must write
//! nothing). A pause cancels what waits there, and a resume starts every queue again.
//!
//! Whatever starts queues is the [`Starter`]'s: at the start of a session, when the sync is
//! back, after a nudge or a resume, here, and when the user tries a message again or takes one
//! back ([`Asks`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::{Client, SendOutsideWasm};
use matrix_sdk_ui::RoomListService;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use super::late_devices::LateDevices;
use super::late_members::{self, LateMembers};
use crate::crash::catch_unwind_future;
use crate::rt;
use crate::time::Instant;

/// The pauses before a room's queue is started again, by the failures in a row there.
pub(super) const PAUSES: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// A failure this long after the room's last one starts a new row.
const QUIET: Duration = Duration::from_secs(120);

/// The rooms whose queue is due to start again, for the session loop (see [`restart`]).
/// Each room comes once per failure, and a failure needs a send, which needs a queue
/// that runs; or once for each failed message that the user tries again or takes back:
/// nothing piles up while the loop is paused.
pub(super) type Due = UnboundedReceiver<Vec<OwnedRoomId>>;

/// Where rooms are said to be [`Due`].
pub(super) type Asks = UnboundedSender<Vec<OwnedRoomId>>;

/// The task that says when the queues are to start again; it ends with the session
/// (dropped), when the SDK's error channel closes, or when [`Due`] is dropped.
pub(super) struct SendRetry {
    task: rt::AbortHandle,
    asks: Asks,
}

impl Drop for SendRetry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SendRetry {
    /// With `pauses` before a room's queue is started again ([`PAUSES`]; the tests' are
    /// short).
    pub(super) fn start(client: Client, pauses: &'static [Duration]) -> (Self, Due) {
        Self::start_with(client, pauses, Arc::default())
    }

    /// [`Self::start`], counting the turns of its loop in `turns` (a test sees that it waits
    /// without waking).
    fn start_with(
        client: Client,
        pauses: &'static [Duration],
        turns: Arc<AtomicUsize>,
    ) -> (Self, Due) {
        let (due, due_rx) = unbounded_channel();
        let asks = due.clone();
        let task = rt::spawn(async move {
            // A panic here only ends the restarts: the session loop still starts every
            // queue again when the sync comes back, as before.
            if crate::crash::catch_unwind_future(run(client, pauses, turns, due))
                .await
                .is_err()
            {
                tracing::warn!("the send-queue restarts stopped after a panic");
            }
        });
        (
            Self {
                task: task.abort_handle(),
                asks,
            },
            due_rx,
        )
    }

    /// For the user's part in it: a message tried again or taken back has its room's queue
    /// started the same way.
    pub(super) fn asks(&self) -> Asks {
        self.asks.clone()
    }
}

/// What is known of a room whose queue stopped.
struct Row {
    /// Failures in a row.
    failures: usize,
    /// When the last one came.
    failed_at: Instant,
    /// When its queue is to be started again, if it waits for that.
    due: Option<Instant>,
}

/// The rooms whose queue stopped, and when a sync last answered.
#[derive(Default)]
struct Rows {
    rows: HashMap<OwnedRoomId, Row>,
    answered_at: Option<Instant>,
}

impl Rows {
    /// `room_id`'s queue stopped at `now` on a failure that may pass: the pause before it
    /// is started again.
    fn failed(&mut self, room_id: OwnedRoomId, now: Instant, pauses: &[Duration]) -> Duration {
        let row = self.rows.entry(room_id).or_insert(Row {
            failures: 0,
            failed_at: now,
            due: None,
        });
        if now.saturating_duration_since(row.failed_at) >= QUIET {
            row.failures = 0;
        }
        row.failures += 1;
        row.failed_at = now;
        let pause = pauses
            .get(row.failures.saturating_sub(1))
            .or(pauses.last())
            .copied()
            .unwrap_or_default();
        row.due = Some(now + pause);
        pause
    }

    /// Failures were missed (the SDK's channel ran over): the rooms whose queue stands
    /// still are seen to as if each had failed once more, after the longest pause.
    fn missed(
        &mut self,
        rooms: impl IntoIterator<Item = OwnedRoomId>,
        now: Instant,
        pauses: &[Duration],
    ) {
        for room_id in rooms {
            let row = self.rows.entry(room_id).or_insert(Row {
                failures: 0,
                failed_at: now,
                due: None,
            });
            row.failures += 1;
            row.failed_at = now;
            row.due = Some(now + pauses.last().copied().unwrap_or_default());
        }
    }

    /// A sync answered at `now`.
    fn answered(&mut self, now: Instant) {
        self.answered_at = Some(now);
    }

    /// When a queue is next to be started: only rooms where a sync answered after the
    /// failure count, the others wait for the next answer. (Counting those too, a failure
    /// while no sync answered woke the loop at once, again and again, until one did.)
    fn next(&self) -> Option<Instant> {
        self.rows
            .values()
            .filter(|row| !unanswered(self.answered_at, row))
            .filter_map(|row| row.due)
            .min()
    }

    /// The rooms whose queue is to be started at `now`: their pause is over, and a sync
    /// answered after their failure.
    fn take_due(&mut self, now: Instant) -> Vec<OwnedRoomId> {
        let answered_at = self.answered_at;
        let mut due = Vec::new();
        for (room_id, row) in &mut self.rows {
            if row.due.is_some_and(|at| at <= now) && !unanswered(answered_at, row) {
                row.due = None;
                due.push(room_id.clone());
            }
        }
        due
    }

    /// Rows of rooms long quiet go (the map stays as small as the rooms that fail).
    fn forget_quiet(&mut self, now: Instant) {
        self.rows.retain(|_, row| {
            row.due.is_some() || now.saturating_duration_since(row.failed_at) < QUIET
        });
    }
}

/// Whether `row` still waits for a sync to answer after its failure.
fn unanswered(answered_at: Option<Instant>, row: &Row) -> bool {
    answered_at.is_none_or(|answered| answered < row.failed_at)
}

async fn run(client: Client, pauses: &'static [Duration], turns: Arc<AtomicUsize>, due: Asks) {
    let mut errors = client.send_queue().subscribe_errors();
    let mut rows = Rows::default();
    let mut beat = std::pin::pin!(client.wait_for_sync());
    loop {
        turns.fetch_add(1, Ordering::Relaxed);
        let next = rows.next();
        tokio::select! {
            error = errors.recv() => match error {
                Ok(error) if error.is_recoverable => {
                    let pause = rows.failed(error.room_id, Instant::now(), pauses);
                    tracing::debug!(pause_s = pause.as_secs(), "a room's send queue stopped");
                }
                // Not recoverable: the message waits for the user (Enter or Del).
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {
                    let stopped = client
                        .joined_rooms()
                        .into_iter()
                        .filter(|room| !room.send_queue().is_enabled())
                        .map(|room| room.room_id().to_owned());
                    rows.missed(stopped, Instant::now(), pauses);
                }
                Err(RecvError::Closed) => break,
            },
            () = &mut beat => {
                beat.set(client.wait_for_sync());
                let now = Instant::now();
                rows.answered(now);
                if !hand_over(&client, &due, rows.take_due(now)) {
                    break;
                }
            }
            () = super::until(next) => {
                // A timer may wake a little early (the browser's to the millisecond):
                // what it woke for is due all the same, and not woken for once more.
                let now = next.map_or_else(Instant::now, |at| Instant::now().max(at));
                if !hand_over(&client, &due, rows.take_due(now)) {
                    break;
                }
            }
        }
        rows.forget_quiet(Instant::now());
    }
}

/// Tells the session loop which of `rooms` are due (none: nothing to tell): those the user is
/// still in. A room left meanwhile keeps what did not go out, as the SDK left it. `false` once
/// the loop no longer listens (the session ended).
fn hand_over(client: &Client, due: &Asks, mut rooms: Vec<OwnedRoomId>) -> bool {
    rooms.retain(|room_id| {
        let room = client.get_room(room_id);
        room.is_some_and(|room| room.state() == matrix_sdk::RoomState::Joined)
    });
    rooms.is_empty() || due.send(rooms).is_ok()
}

/// Starts send queues, once the room list is up to date and the members of the rooms are
/// looked at: who came while there was no connection is told in the list's answers, and is to
/// read what waited for it too. So is a device that is new since then (`late_devices`). Those
/// are asked for first, which takes a while at times: what is written meanwhile is looked at.
///
/// Its work runs beside the session loop, one piece after the other, and the loop ends it at a
/// pause or a fence. Each piece waits until a moment set when it was made: with one before it
/// that waits in vain, it still starts its queues once the patience is over.
#[derive(Clone)]
pub(super) struct Starter {
    client: Client,
    list: Arc<RoomListService>,
    late_members: LateMembers,
    late_devices: LateDevices,
    /// How long the list is waited for.
    patience: Duration,
}

impl Starter {
    pub(super) fn new(
        client: Client,
        list: Arc<RoomListService>,
        late_members: LateMembers,
        late_devices: LateDevices,
        patience: Duration,
    ) -> Self {
        Self {
            client,
            list,
            late_members,
            late_devices,
            patience,
        }
    }

    /// Starts every queue. What waited since the last session goes out too: the SDK starts a
    /// room's queue only when it is first asked for. A failure the SDK takes as passing (a
    /// network error) stopped a queue, and what waits in it goes out now; what the server
    /// refused waits for the user.
    pub(super) fn every_queue(self) -> impl Future<Output = ()> + SendOutsideWasm + 'static {
        let until = Instant::now() + self.patience;
        self.every_queue_by(until)
    }

    /// [`Self::every_queue`], when the start of the sync that is to bring the list up to date
    /// `has_begun` (or never does): what the list says before is of an earlier one.
    pub(super) fn every_queue_after(
        self,
        has_begun: oneshot::Receiver<()>,
    ) -> impl Future<Output = ()> + SendOutsideWasm + 'static {
        let until = Instant::now() + self.patience;
        async move {
            let _ = rt::timeout(left(until), has_begun).await;
            self.every_queue_by(until).await;
        }
    }

    async fn every_queue_by(self, until: Instant) {
        late_members::list_is_up_to_date(&self.list, left(until)).await;
        let waiting = self.client.state_store().load_rooms_with_unsent_requests();
        let waiting = waiting.await.unwrap_or_default();
        self.late_devices.ask(&self.client, &waiting).await;
        // (The queues start as well if that panics: whatever waits would wait for good.)
        let looks = self.late_members.look_where_something_waits(&self.client);
        let _panicked = catch_unwind_future(looks).await;
        if self.is_fenced() {
            return;
        }
        let queues = self.client.send_queue();
        let _ = rt::timeout(super::SYNC_START_TIMEOUT, queues.set_enabled(true)).await;
    }

    /// Starts the queues of `rooms`.
    pub(super) fn queues_of(
        self,
        rooms: Vec<OwnedRoomId>,
    ) -> impl Future<Output = ()> + SendOutsideWasm + 'static {
        let until = Instant::now() + self.patience;
        async move {
            late_members::list_is_up_to_date(&self.list, left(until)).await;
            self.late_devices.ask(&self.client, &rooms).await;
            let looks = async {
                for room_id in &rooms {
                    if let Some(room) = self.client.get_room(room_id) {
                        self.late_members.look(&room).await;
                    }
                }
            };
            let _panicked = catch_unwind_future(Box::pin(looks)).await;
            if !self.is_fenced() {
                restart(&self.client, rooms);
            }
        }
    }

    /// Nothing starts behind the fence, also if the session loop has not seen it yet. Whoever
    /// lifts it and goes on sends `ResumeSync` next, and that starts every queue, whether the
    /// loop had paused or not.
    fn is_fenced(&self) -> bool {
        self.late_devices.is_fenced()
    }
}

/// How long it is `until` then.
fn left(until: Instant) -> Duration {
    until.saturating_duration_since(Instant::now())
}

/// Starts the queues of `rooms` again.
pub(super) fn restart(client: &Client, rooms: Vec<OwnedRoomId>) {
    for room_id in rooms {
        if let Some(room) = client.get_room(&room_id)
            && !room.send_queue().is_enabled()
        {
            tracing::info!("starting a room's send queue again");
            room.send_queue().set_enabled(true);
        }
    }
}

/// The text of a message that could not be sent: `reason`, and when the failure may pass,
/// that it is tried again by itself (the queue is started again, here or when the sync
/// is back).
pub(super) fn send_error(reason: String, recoverable: bool) -> String {
    match (recoverable, reason.is_empty()) {
        (true, true) => "trying again".to_owned(),
        (true, false) => format!("{reason} · trying again"),
        (false, _) => reason,
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::OwnedRoomId;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use serde_json::json;

    use super::{PAUSES, QUIET, Rows, SendRetry};
    use crate::matrix::spaces::fake;
    use crate::time::Instant;

    fn room(id: &str) -> OwnedRoomId {
        id.try_into().unwrap()
    }

    /// A stand-in server whose room `!r` takes a message on the `ok_from`th try (from 0)
    /// and answers the ones before with `status`, counting them in `sends`.
    async fn sending(status: u16, ok_from: usize, sends: Arc<AtomicUsize>) -> fake::Server {
        let rooms = json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } });
        fake::Server::answering(
            rooms,
            Box::new(move |request| {
                // Not encrypted (the sync of the stand-in says nothing of it).
                if request.method == "GET" && request.path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        r#"{"errcode":"M_NOT_FOUND","error":"no such state"}"#.to_owned(),
                    ));
                }
                (request.method == "PUT" && request.path.contains("/send/")).then(|| {
                    if sends.fetch_add(1, Ordering::SeqCst) < ok_from {
                        fake::Reply::Status(
                            status,
                            r#"{"errcode":"M_UNKNOWN","error":"no"}"#.to_owned(),
                        )
                    } else {
                        fake::Reply::Json(r#"{"event_id":"$sent"}"#.to_owned())
                    }
                })
            }),
        )
        .await
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(15), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"));
    }

    /// A message whose sending failed in a way that may pass (a 502) is sent by itself
    /// once the pause is over and a sync has answered since; before, the room's queue
    /// stayed stopped while the sync was fine, and the message "not sent" until the user
    /// pressed Enter on it. Without a sync answering it waits, and its loop sleeps
    /// meanwhile: it once woke at once, again and again, until a sync answered. The retry
    /// starts no queue itself: it hands the room to the session loop, which starts it on
    /// its queue of sync operations and not while it is paused or fenced (it once started
    /// it itself, in a frozen tab too).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_that_failed_on_a_passing_error_is_sent_again_once_the_sync_answers() {
        static PAUSES: [Duration; 1] = [Duration::from_millis(300)];
        let sends = Arc::new(AtomicUsize::new(0));
        // The send queue tries three times (`RequestConfig::short_retry`): all three fail.
        let server = sending(502, 3, sends.clone()).await;
        let client = fake::client(&server).await;
        let turns = Arc::new(AtomicUsize::new(0));
        let (_retry, mut due) = SendRetry::start_with(client.clone(), &PAUSES, turns.clone());
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from("!r:localhost").unwrap())
            .unwrap();
        room.send_queue()
            .send(RoomMessageEventContent::text_plain("hello").into())
            .await
            .unwrap();

        until("the 502 stops the room's queue", || {
            !room.send_queue().is_enabled() && sends.load(Ordering::SeqCst) >= 3
        })
        .await;
        // The pause is over, but no sync answered since: it waits, asleep.
        let before = turns.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!room.send_queue().is_enabled());
        assert_eq!(sends.load(Ordering::SeqCst), 3);
        let woke = turns.load(Ordering::SeqCst) - before;
        assert!(
            woke <= 2,
            "the loop woke {woke} times while nothing changed"
        );

        assert!(due.try_recv().is_err(), "nothing due yet");

        client.sync_once(SyncSettings::default()).await.unwrap();
        let rooms = tokio::time::timeout(Duration::from_secs(15), due.recv())
            .await
            .expect("due once a sync answered")
            .expect("the retry runs");
        let stopped = OwnedRoomId::try_from("!r:localhost").unwrap();
        assert_eq!(rooms, vec![stopped]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !room.send_queue().is_enabled(),
            "the session loop starts it, not the retry"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 3);

        super::restart(&client, rooms);
        until("sent again once started", || {
            sends.load(Ordering::SeqCst) >= 4
        })
        .await;
        assert!(room.send_queue().is_enabled());
    }

    /// A failure that does not pass (a refusal) is left to the user: the queue is not
    /// started again, whatever the sync does.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_the_server_refuses_is_not_sent_again_by_itself() {
        static PAUSES: [Duration; 1] = [Duration::from_millis(100)];
        let sends = Arc::new(AtomicUsize::new(0));
        let server = sending(403, usize::MAX, sends.clone()).await;
        let client = fake::client(&server).await;
        let (_retry, mut due) = SendRetry::start_with(client.clone(), &PAUSES, Arc::default());
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from("!r:localhost").unwrap())
            .unwrap();
        room.send_queue()
            .send(RoomMessageEventContent::text_plain("hello").into())
            .await
            .unwrap();
        until("the refusal comes", || sends.load(Ordering::SeqCst) >= 1).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(sends.load(Ordering::SeqCst), 1, "tried once");
        assert!(due.try_recv().is_err(), "never due");
    }

    /// A room's queue is started again only once a sync has answered after its failure,
    /// and nothing is due before: the loop has no deadline to wake for.
    #[test]
    fn a_failure_while_no_sync_answers_is_due_only_once_one_does() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut rows = Rows::default();
        assert_eq!(rows.failed(room("!a:x"), t0, &PAUSES), s(5));
        assert_eq!(rows.next(), None, "no sync answered");
        assert!(rows.take_due(t0 + s(60)).is_empty());
        // A sync that answered before the failure says nothing of it.
        let mut earlier = Rows::default();
        earlier.answered(t0);
        earlier.failed(room("!a:x"), t0 + s(1), &PAUSES);
        assert_eq!(earlier.next(), None);

        rows.answered(t0 + s(2));
        assert_eq!(rows.next(), Some(t0 + s(5)), "its pause");
        assert!(rows.take_due(t0 + s(4)).is_empty());
        assert_eq!(rows.take_due(t0 + s(5)), vec![room("!a:x")]);
        assert_eq!(rows.next(), None, "started");
        // An answer after the pause starts it at once.
        rows.failed(room("!a:x"), t0 + s(10), &PAUSES);
        assert_eq!(rows.take_due(t0 + s(30)), Vec::<OwnedRoomId>::new());
        rows.answered(t0 + s(31));
        assert_eq!(rows.take_due(t0 + s(31)), vec![room("!a:x")]);
    }

    /// The pauses grow with the failures in a row in a room, up to a minute; a failure
    /// long after the last starts a new row; missed failures get the longest pause.
    #[test]
    fn the_pauses_grow_with_the_failures_in_a_row_and_start_small_after_a_quiet_time() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut rows = Rows::default();
        let pauses: Vec<u64> = (0..6)
            .map(|n| rows.failed(room("!a:x"), t0 + s(n), &PAUSES).as_secs())
            .collect();
        assert_eq!(pauses, [5, 10, 20, 40, 60, 60]);
        assert_eq!(
            rows.failed(room("!b:x"), t0 + s(6), &PAUSES),
            s(5),
            "another room"
        );
        let later = t0 + s(5) + QUIET;
        assert_eq!(
            rows.failed(room("!a:x"), later, &PAUSES),
            s(5),
            "after a quiet time"
        );

        let mut missed = Rows::default();
        missed.missed([room("!c:x")], t0, &PAUSES);
        missed.answered(t0);
        assert_eq!(missed.next(), Some(t0 + s(60)));

        // Rows long quiet go; one that waits stays.
        rows.forget_quiet(later + QUIET);
        assert!(rows.rows.contains_key(&room("!a:x")));
        rows.answered(later + QUIET);
        rows.take_due(later + QUIET);
        rows.forget_quiet(later + QUIET + QUIET);
        assert!(rows.rows.is_empty());
    }

    /// A room the user left meanwhile keeps its queue as the SDK left it. Their own try of a
    /// message starts it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_left_meanwhile_keeps_its_queue_stopped_unless_the_user_tries_again() {
        let rooms = json!({
            "join": { "!r:localhost": fake::joined(false, vec![]) },
            "leave": { "!l:localhost": fake::left(false) },
        });
        let server = fake::Server::start(rooms).await;
        let client = fake::client(&server).await;
        let left = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from("!l:localhost").unwrap())
            .unwrap();
        let joined = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from("!r:localhost").unwrap())
            .unwrap();
        left.send_queue().set_enabled(false);
        joined.send_queue().set_enabled(false);
        let (due, mut due_rx) = tokio::sync::mpsc::unbounded_channel();
        let both = vec![room("!l:localhost"), room("!r:localhost")];
        assert!(super::hand_over(&client, &due, both));
        let rooms = due_rx.try_recv().unwrap();
        super::restart(&client, rooms);
        assert!(!left.send_queue().is_enabled());
        assert!(joined.send_queue().is_enabled());
        // The server refuses the message then, and the user is told.
        super::restart(&client, vec![room("!l:localhost")]);
        assert!(left.send_queue().is_enabled());
    }

    /// A room list that never comes (no answer to the sync): what the user tries again goes
    /// out once the patience is over, counted from then, with another start of the queues
    /// before it that waits in vain too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_queue_is_started_after_the_patience_whatever_waits_before_it() {
        const PATIENCE: Duration = Duration::from_secs(1);
        let rooms = json!({ "join": {
            "!a:localhost": fake::joined(false, vec![]),
            "!b:localhost": fake::joined(false, vec![]),
        } });
        let server = fake::Server::start(rooms).await;
        let client = fake::client(&server).await;
        let queue = |id: &str| client.get_room(&room(id)).unwrap().send_queue();
        for id in ["!a:localhost", "!b:localhost"] {
            queue(id).set_enabled(false);
        }
        let list = matrix_sdk_ui::RoomListService::new(client.clone());
        let starter = super::Starter::new(
            client.clone(),
            Arc::new(list.await.unwrap()),
            Default::default(),
            Default::default(),
            PATIENCE,
        );
        let mut ops = crate::matrix::SyncOpRunner::default();
        let asked_at = Instant::now();
        let (_never_begun, has_begun) = tokio::sync::oneshot::channel();
        ops.enqueue(starter.clone().every_queue_after(has_begun));
        ops.enqueue(starter.clone().queues_of(vec![room("!a:localhost")]));
        ops.enqueue(starter.queues_of(vec![room("!b:localhost")]));
        tokio::time::sleep(PATIENCE / 2).await;
        assert!(!queue("!a:localhost").is_enabled());
        until("the queues start", || {
            queue("!a:localhost").is_enabled() && queue("!b:localhost").is_enabled()
        })
        .await;
        let took = asked_at.elapsed();
        assert!(took >= PATIENCE && took < PATIENCE * 2, "{took:?}");
    }

    #[test]
    fn a_failure_that_may_pass_says_it_is_tried_again() {
        assert_eq!(
            super::send_error("the server could not be reached".into(), true),
            "the server could not be reached · trying again"
        );
        assert_eq!(super::send_error(String::new(), true), "trying again");
        assert_eq!(
            super::send_error("not allowed in this room".into(), false),
            "not allowed in this room"
        );
    }
}
