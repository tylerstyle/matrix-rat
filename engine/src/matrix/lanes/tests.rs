use std::sync::atomic::Ordering;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::RoomId;
use tokio::sync::{mpsc, oneshot};

use super::{Answer, Lanes, Limits, Rest, Step, Turn, Waiting, Why};
use crate::matrix::fence::Unfenced;
use crate::matrix::keep_tokens::{keep_tokens_saved_with_initial, save_unless_fenced};
use crate::matrix::left::{LeftRooms, testing::Server};
use crate::matrix::outbox::{BROKEN, ByHand, Outbox};
use crate::matrix::{
    MatrixEvent, MatrixEventRx, MatrixEventTx, MatrixHandle, matrix_event_channel,
};

const HERE: &str = "!here:localhost";
const THERE: &str = "!there:localhost";

/// What a stopped write has in these tests.
const STOP: Duration = Duration::from_millis(200);
/// How long something waits in these tests before the user is told.
const MOMENT: Duration = Duration::from_millis(100);

struct Stage {
    client: Client,
    lanes: Lanes,
    left: LeftRooms,
    events: MatrixEventTx,
    told: MatrixEventRx,
}

impl Stage {
    async fn new() -> Self {
        Self::with(Outbox::nobody()).await
    }

    /// With a handle that raises and takes down the write fence.
    async fn behind_a_fence() -> (Self, MatrixHandle) {
        let (handle, _) = MatrixHandle::for_test();
        let outbox = Outbox::nobody_behind(handle.fence_is_up.subscribe());
        (Self::with(outbox).await, handle)
    }

    async fn with(outbox: Outbox) -> Self {
        let server = Server {
            joined: vec![HERE, THERE],
            ..Server::default()
        };
        let client = server.client().await;
        let left = LeftRooms::default();
        let (events, told) = matrix_event_channel();
        let mut lanes = Lanes::new(events.clone(), outbox, left.clone());
        lanes.set_limits(Limits {
            stop: STOP,
            pieces: 3,
            moment: MOMENT,
            ..Limits::default()
        });
        Self {
            client,
            lanes,
            left,
            events,
            told,
        }
    }

    fn answer(&self, send: u64) -> Answer {
        Answer::new(self.events.clone(), move |why| match why {
            Why::Stopped => not_sent(send, "stopped"),
            Why::Unsure => MatrixEvent::TextUnsure(send),
            Why::Because(why) => not_sent(send, &why),
        })
    }

    /// A piece that writes for as long as `written` is not told.
    fn writes(&self, send: u64, room: &str, written: impl Future<Output = ()> + Send + 'static) {
        self.writes_for(self.answer(send), send, room, written);
    }

    /// [`Self::writes`], with an answer of its own.
    fn writes_for(
        &self,
        answer: Answer,
        send: u64,
        room: &str,
        written: impl Future<Output = ()> + Send + 'static,
    ) {
        let room = id(room);
        let at = self.client.get_room(room).unwrap();
        let work = move |mut turn: Turn, mut answer: Answer| async move {
            if turn.write(&at, &mut answer, written).await.is_some() {
                answer.give(MatrixEvent::TextQueued(send));
            }
        };
        self.lanes.push(room, None, Rest::of(1), answer, work);
    }

    /// The next `n` answers.
    async fn hears(&mut self, n: usize) -> Vec<String> {
        let mut all = Vec::new();
        while all.len() < n {
            let next = tokio::time::timeout(Duration::from_secs(10), self.told.recv()).await;
            all.push(match next.expect("an answer").expect("the lanes go on") {
                MatrixEvent::TextQueued(send) => format!("{send} sent"),
                MatrixEvent::TextUnsure(send) => format!("{send} unsure"),
                // (Of its own tests.)
                MatrixEvent::SendsWait { .. } => continue,
                MatrixEvent::TextNotSent { send, reason } => format!("{send} {reason}"),
                other => panic!("{other:?}"),
            });
        }
        all
    }

    fn hears_nothing(&mut self) {
        while let Ok(event) = self.told.try_recv() {
            assert!(matches!(event, MatrixEvent::SendsWait { .. }), "{event:?}");
        }
    }

    /// What waits in the room `HERE`, once that is told.
    async fn waits(&mut self) -> Option<Waiting> {
        let next = async {
            loop {
                if let Some(MatrixEvent::SendsWait { room_id, waiting }) = self.told.recv().await {
                    assert_eq!(room_id, HERE);
                    return waiting;
                }
            }
        };
        let next = tokio::time::timeout(Duration::from_secs(10), next).await;
        next.expect("the app is told")
    }
}

fn id(room: &str) -> &RoomId {
    <&RoomId>::try_from(room).unwrap()
}

fn not_sent(send: u64, why: &str) -> MatrixEvent {
    MatrixEvent::TextNotSent {
        send,
        reason: why.to_owned(),
    }
}

/// Something that goes on until it is let, and says that it has begun.
fn held() -> (
    oneshot::Sender<()>,
    oneshot::Receiver<()>,
    impl Future<Output = ()> + Send,
) {
    let (go, goes) = oneshot::channel();
    let (begins, begun) = oneshot::channel();
    let work = async move {
        let _ = begins.send(());
        let _ = goes.await;
    };
    (go, begun, work)
}

#[tokio::test]
async fn what_is_sent_in_a_room_goes_one_after_the_other_and_no_other_room_waits() {
    let mut stage = Stage::new().await;
    let (go, begun, first) = held();
    stage.writes(1, HERE, first);
    stage.writes(2, HERE, async {});
    begun.await.unwrap();
    stage.writes(3, THERE, async {});
    assert_eq!(stage.hears(1).await, ["3 sent"]);
    go.send(()).unwrap();
    assert_eq!(stage.hears(2).await, ["1 sent", "2 sent"]);
    // Nothing is kept of a room in which nothing is on its way.
    stage.lanes.empty().await;
    assert!(stage.lanes.rooms().is_empty());
    // And it is begun anew.
    stage.writes(4, HERE, async {});
    assert_eq!(stage.hears(1).await, ["4 sent"]);
}

#[tokio::test]
async fn more_than_a_lane_holds_is_not_sent_and_says_why() {
    let mut stage = Stage::new().await;
    let (go, begun, first) = held();
    stage.writes(1, HERE, first);
    begun.await.unwrap();
    for send in 2..=5 {
        stage.writes(send, HERE, async {});
    }
    let full = "5 3 messages wait in this room already";
    assert_eq!(stage.hears(1).await, [full]);
    go.send(()).unwrap();
    let rest = ["1 sent", "2 sent", "3 sent", "4 sent"];
    assert_eq!(stage.hears(4).await, rest);
}

#[tokio::test]
async fn a_piece_that_panics_is_answered_and_the_next_goes_on() {
    let mut stage = Stage::new().await;
    let work = |mut turn: Turn, answer: Answer| async move {
        let _answer = answer;
        turn.ready(async { panic!("synthetic panic while it is made ready") })
            .await
            .unwrap_or(())
    };
    stage
        .lanes
        .push(id(HERE), None, Rest::of(1), stage.answer(1), work);
    stage.writes(2, HERE, async { panic!("synthetic panic in the write") });
    stage.writes(3, HERE, async {});
    // Of the second it is not known what the queue has.
    let answers = ["1 unexpected error", "2 unsure", "3 sent"];
    assert_eq!(stage.hears(3).await, answers);
}

#[tokio::test]
async fn a_stop_gives_up_what_is_made_ready_at_once_and_what_waits_behind_it_first() {
    let mut stage = Stage::new().await;
    let (begins, begun) = oneshot::channel();
    let work = |mut turn: Turn, answer: Answer| async move {
        let _answer = answer;
        let _ = begins.send(());
        let made = turn.ready(std::future::pending::<()>()).await;
        assert!(made.is_none());
    };
    stage
        .lanes
        .push(id(HERE), None, Rest::of(1), stage.answer(1), work);
    stage.writes(2, HERE, async {});
    stage.writes(3, HERE, async {});
    begun.await.unwrap();
    let started = tokio::time::Instant::now();
    stage.lanes.stop().await;
    assert!(started.elapsed() < STOP, "{:?}", started.elapsed());
    // Each text comes back above the one before.
    let answers = ["3 stopped", "2 stopped", "1 stopped"];
    assert_eq!(stage.hears(3).await, answers);
    // What comes too late is not begun.
    stage.writes(4, HERE, async {});
    assert_eq!(stage.hears(1).await, ["4 stopped"]);
    assert!(stage.lanes.rooms().is_empty());
}

/// Whoever asks what is not sent yet looks here first, and at the send queue then: what is on its
/// way from the one to the other must not be missed by both.
#[tokio::test]
async fn what_the_app_does_not_know_of_is_here_until_it_is_written() {
    let stage = Stage::new().await;
    let (begins, begun) = oneshot::channel();
    let (ends, ended) = oneshot::channel::<()>();
    stage.writes_for(stage.answer(1).alone(), 1, HERE, async move {
        let _ = begins.send(());
        let _ = ended.await;
    });
    begun.await.unwrap();
    let waits_in = |asked: &str| stage.lanes.alone_waits(|room| room == asked);
    assert!(stage.lanes.alone_waits(|_| true) && waits_in(HERE) && !waits_in(THERE));
    ends.send(()).unwrap();
    stage.lanes.empty().await;
    assert!(!stage.lanes.alone_waits(|_| true));
}

#[tokio::test]
async fn a_stop_waits_for_what_is_being_written() {
    let mut stage = Stage::new().await;
    let (begins, begun) = oneshot::channel();
    stage.writes(1, HERE, async move {
        let _ = begins.send(());
        tokio::time::sleep(STOP / 4).await;
    });
    begun.await.unwrap();
    stage.lanes.stop().await;
    assert_eq!(stage.hears(1).await, ["1 sent"]);
}

/// The window that remains: the store may have the message or not, and the answer claims neither.
#[tokio::test]
async fn a_write_that_does_not_end_after_a_stop_is_not_said_to_be_lost() {
    let mut stage = Stage::new().await;
    let (_go, begun, never) = held();
    stage.writes(1, HERE, never);
    stage.writes(2, HERE, async {});
    begun.await.unwrap();
    let started = tokio::time::Instant::now();
    stage.lanes.stop().await;
    let took = started.elapsed();
    assert!(took >= STOP && took < STOP + super::STOP_SPARE, "{took:?}");
    assert_eq!(stage.hears(2).await, ["2 stopped", "1 unsure"]);
}

/// A worker that crashes cannot wait for anything: the lanes end by themselves.
#[tokio::test]
async fn a_stop_nobody_waits_for_is_answered_too() {
    let mut stage = Stage::new().await;
    let (go, begun, first) = held();
    stage.writes(1, HERE, first);
    let (_never, begun_there, there) = held();
    stage.writes(2, THERE, there);
    begun.await.unwrap();
    begun_there.await.unwrap();
    stage.lanes.stop_now();
    go.send(()).unwrap();
    assert_eq!(stage.hears(2).await, ["1 sent", "2 unsure"]);
}

#[tokio::test]
async fn nothing_is_written_while_the_worker_may_not() {
    let (mut stage, handle) = Stage::behind_a_fence().await;
    handle.arm_write_fence();
    stage.writes(1, HERE, async {});
    tokio::time::sleep(Duration::from_millis(50)).await;
    stage.hears_nothing();
    handle.disarm_write_fence();
    assert_eq!(stage.hears(1).await, ["1 sent"]);
    // The end of the session is not waited for behind it.
    handle.arm_write_fence();
    stage.writes(2, HERE, async {});
    stage.lanes.stop().await;
    assert_eq!(stage.hears(1).await, ["2 stopped"]);
}

#[tokio::test]
async fn nothing_is_written_in_a_room_that_was_left_meanwhile() {
    let mut stage = Stage::new().await;
    let (go, begun, first) = held();
    stage.writes(1, HERE, first);
    stage.writes(2, HERE, async {});
    begun.await.unwrap();
    stage.left.mark(id(HERE));
    go.send(()).unwrap();
    let gone = "2 you are not in this room any more";
    assert_eq!(stage.hears(2).await, ["1 sent", gone]);
}

/// Whoever turns the send queues has broken down for good, so what is put into one would lie there
/// without a word.
#[tokio::test]
async fn nothing_is_taken_once_nothing_goes_any_more() {
    let session = ByHand::quick();
    let mut stage = Stage::with(session.outbox()).await;
    stage.writes(1, HERE, async {});
    assert_eq!(stage.hears(1).await, ["1 sent"]);
    assert!(stage.lanes.refuses(id(HERE)).is_none());
    session.breaks_for_good();
    let refused = stage.lanes.refuses(id(HERE));
    assert!(matches!(refused, Some(Why::Because(why)) if why == BROKEN));
    stage.writes(2, HERE, async {});
    assert_eq!(stage.hears(1).await, [format!("2 {BROKEN}")]);
}

/// The lanes of two rooms wait for the write fence, and so do the session's tokens.
#[tokio::test]
async fn the_fence_that_comes_down_lets_every_lane_go_on_and_the_tokens_be_saved() {
    let (mut stage, handle) = Stage::behind_a_fence().await;
    handle.arm_write_fence();
    let (_news, changes) = tokio::sync::broadcast::channel(1);
    let (saved, mut saves) = mpsc::unbounded_channel();
    let fenced = handle.fenced.clone();
    let save = move || {
        save_unless_fenced(
            {
                let fenced = fenced.clone();
                move || fenced.load(Ordering::SeqCst)
            },
            {
                let saved = saved.clone();
                async move {
                    let _ = saved.send(());
                    Ok(())
                }
            },
        )
    };
    // (No other try is due while the test runs.)
    let hour = Duration::from_secs(3600);
    let unfenced = Unfenced::of(&handle.fence_is_up);
    let saver = keep_tokens_saved_with_initial(changes, true, unfenced, save, |_| {}, hour);
    let saver = tokio::spawn(saver);
    stage.writes(1, HERE, async {});
    stage.writes(2, THERE, async {});
    tokio::time::sleep(Duration::from_millis(50)).await;
    stage.hears_nothing();
    assert!(saves.try_recv().is_err());

    handle.disarm_write_fence();
    let mut heard = stage.hears(2).await;
    heard.sort();
    assert_eq!(heard, ["1 sent", "2 sent"]);
    let saves = tokio::time::timeout(Duration::from_secs(5), saves.recv()).await;
    assert_eq!(saves, Ok(Some(())), "the tokens are not saved");
    saver.abort();
}

/// What the wait for the store costs a message (see [`Turn::may_write`]), as it reads all that
/// waits in the room: nothing, and 300 messages.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: run alone and in release, see crate::measure"]
async fn measure_the_wait_for_the_store() {
    use crate::matrix::spaces::fake;
    use crate::measure::Times;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    if !crate::measure::wanted() {
        return;
    }
    let root = std::env::temp_dir().join(format!("mr-measure-lanes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let rooms = serde_json::json!({ "join": { HERE: fake::joined(false, vec![]) } });
    let server = fake::Server::answering(rooms, Box::new(|_| None)).await;
    let client = fake::client_with_databases(&server, &root).await;
    client.send_queue().set_enabled(false).await;
    let queue = client.get_room(id(HERE)).unwrap().send_queue();
    let mut waiting = 0;
    for more in [1, 299] {
        for _ in 0..more {
            let text = RoomMessageEventContent::text_plain("a message of some words ".repeat(5));
            queue.send(text.into()).await.unwrap();
        }
        waiting += more;
        let mut all = Vec::new();
        for _ in 0..200 {
            let started = std::time::Instant::now();
            let (echoes, _) = queue.subscribe().await.unwrap();
            all.push(started.elapsed());
            assert_eq!(echoes.len(), waiting);
        }
        all.sort();
        println!("{waiting} waiting: {}", Times(all));
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// What goes out within a moment tells nothing: the box would flicker with every message.
#[tokio::test]
async fn what_waits_for_a_moment_is_told_with_its_number_and_its_reason() {
    let mut stage = Stage::new().await;
    // (Longer than a busy machine can take for them.)
    let limits = stage.lanes.limits;
    stage.lanes.set_limits(Limits {
        moment: Duration::from_secs(60),
        ..limits
    });
    for send in 1..=3 {
        stage.writes(send, HERE, tokio::time::sleep(MOMENT / 10));
        let first = stage.told.recv().await;
        assert!(
            matches!(first, Some(MatrixEvent::TextQueued(_))),
            "{first:?}"
        );
    }
    stage.lanes.empty().await;
    assert!(stage.told.try_recv().is_err());
    stage.lanes.set_limits(limits);

    const THREAD: &str = "$thread";
    let (read, _begun, reads) = held();
    let (looked, _begun, looks) = held();
    let files = move |mut turn: Turn, answer: Answer| async move {
        turn.at(Step::Reading("holiday.jpg".to_owned()));
        turn.ready(reads).await;
        turn.one_done();
        let loads = async {
            looks.await;
            Ok(())
        };
        turn.load("the message you answer", loads).await;
        answer.done();
    };
    let root = Some(THREAD.to_owned());
    stage
        .lanes
        .push(id(HERE), root.clone(), Rest::of(3), stage.answer(4), files);
    let waiting = |messages: &[(Option<&str>, usize)], first: &Option<String>, step| Waiting {
        messages: messages
            .iter()
            .map(|(root, n)| (root.map(ToOwned::to_owned), *n))
            .collect(),
        first: first.clone(),
        step,
    };
    let reading = || Step::Reading("holiday.jpg".to_owned());
    let alone = waiting(&[(Some(THREAD), 3)], &root, reading());
    assert_eq!(stage.waits().await, Some(alone));
    let (go, _begun, last) = held();
    stage.writes(5, HERE, last);
    let two = waiting(&[(Some(THREAD), 3), (None, 1)], &root, reading());
    assert_eq!(stage.waits().await, Some(two));
    read.send(()).unwrap();
    let loading = Step::Loading("the message you answer");
    let one_less = waiting(&[(Some(THREAD), 2), (None, 1)], &root, loading);
    assert_eq!(stage.waits().await, Some(one_less));
    looked.send(()).unwrap();
    // What is first now has not waited for a moment itself, perhaps.
    let written = waiting(&[(None, 1)], &None, Step::Writing);
    loop {
        match stage.waits().await {
            Some(now) if now == written => break,
            Some(now) => assert_eq!(now.messages, [(None, 1)]),
            None => {}
        }
    }
    go.send(()).unwrap();
    assert_eq!(stage.waits().await, None);
}

/// A change that starts over, as its message went out in the meantime, gets no more time than one
/// that does not.
#[tokio::test]
async fn all_that_one_piece_loads_has_one_limit_together() {
    let mut stage = Stage::new().await;
    stage.lanes.set_limits(Limits {
        original: Duration::from_millis(1000),
        ..Limits::default()
    });
    let (tell, told) = oneshot::channel();
    let answer = stage.answer(1);
    let work = |mut turn: Turn, answer: Answer| async move {
        let slow = |long| async move {
            tokio::time::sleep(Duration::from_millis(long)).await;
            Ok(())
        };
        // Each alone is within the limit.
        let first = turn.load("it", slow(500)).await;
        let second = turn.load("it", slow(800)).await;
        let _ = tell.send((first, second));
        answer.done();
    };
    stage.lanes.push(id(HERE), None, Rest::of(1), answer, work);
    let (first, second) = told.await.unwrap();
    assert!(first.unwrap().is_ok());
    let why = second.unwrap().unwrap_err().to_string();
    assert_eq!(why, "it could not be loaded in time");
}

/// While the first is still being written, as long as that may take.
#[tokio::test]
async fn what_a_stop_gives_up_is_not_said_to_wait_any_more() {
    let mut stage = Stage::new().await;
    let limits = stage.lanes.limits;
    stage.lanes.set_limits(Limits {
        stop: Duration::from_secs(60),
        ..limits
    });
    let (go, _begun, first) = held();
    stage.writes(1, HERE, first);
    stage.writes(2, HERE, async {});
    let waiting = stage.waits().await.expect("both wait");
    assert_eq!(waiting.messages, [(None, 2)]);
    stage.lanes.stop_now();
    let waiting = stage.waits().await.expect("the first is being written");
    assert_eq!(waiting.messages, [(None, 1)]);
    go.send(()).unwrap();
    assert_eq!(stage.waits().await, None);
}

/// The user cancels a big upload whose message waits, or a file of several. Nobody waits for it any
/// more: not behind another one, and not while it asks the server for something.
#[tokio::test]
async fn what_the_user_takes_out_leaves_its_lane_at_once() {
    let mut stage = Stage::new().await;
    // Its turn has come, and it would go on for ever.
    let loads = |mut turn: Turn, _answer: Answer| async move {
        turn.load("it", std::future::pending::<anyhow::Result<()>>())
            .await;
    };
    let limits = stage.lanes.limits;
    stage.lanes.set_limits(Limits {
        original: Duration::from_secs(60),
        ..limits
    });
    let (first, second) = (Rest::of(1), Rest::of(3));
    let nothing = || Answer::elsewhere(stage.events.clone());
    let push = |rest: &Rest| {
        let rest = rest.clone();
        stage.lanes.push(id(HERE), None, rest, nothing(), loads);
    };
    push(&first);
    push(&second);
    stage.writes(3, HERE, async {});
    let waiting = stage.waits().await.expect("all wait");
    assert_eq!(waiting.messages, [(None, 5)]);

    // One of three files, and then the others.
    stage.lanes.take_out(&second);
    let waiting = stage.waits().await.expect("the others wait");
    assert_eq!(waiting.messages, [(None, 4)]);
    stage.lanes.take_out(&second);
    stage.lanes.take_out(&second);
    let count = |stage: &Stage| {
        let rooms = stage.lanes.rooms();
        rooms.get(id(HERE)).map_or(0, |lane| lane.waiting.len())
    };
    assert_eq!(count(&stage), 1, "only the text waits behind the first");
    stage.lanes.take_out(&first);
    assert_eq!(stage.hears(1).await, ["3 sent"]);
    stage.lanes.empty().await;
    // Something may have been taken out before it came to its lane.
    push_gone(&stage).await;
}

async fn push_gone(stage: &Stage) {
    let gone = Rest::of(1);
    stage.lanes.take_out(&gone);
    let (tell, told) = oneshot::channel();
    let work = |mut turn: Turn, _answer: Answer| async move {
        let _ = tell.send(turn.ready(std::future::pending::<()>()).await);
    };
    let nothing = Answer::elsewhere(stage.events.clone());
    stage.lanes.push(id(HERE), None, gone, nothing, work);
    assert_eq!(told.await, Ok(None));
}
