//! The end of a poll of ours. It goes to the server directly, not through the room's send
//! queue. What that sends is shown at once, with the time of this machine's clock, and the
//! SDK's timeline keeps that time for the end of a poll, also when the event comes back with
//! the server's. It leaves out every vote with a later time than the end's, and the votes have
//! the server's time: by a clock that is behind, votes would be missing that the server had
//! before the end, and by one that is ahead, votes would count that came after it. Nor can the
//! timeline take back an end that the server refuses, and the room's queue stops at it.
//!
//! So a poll is shown as ended once the server has taken the end ([`Ended`]), and an end that
//! fails is said. What goes past the queue can overtake what waits there, and a vote of ours
//! that reaches the server after the end does not count: the end waits for those
//! ([`until_sent`]).

use std::collections::HashSet;

use matrix_sdk::Room;
use matrix_sdk::ruma::EventId;
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
use matrix_sdk::ruma::events::poll::unstable_start::UnstablePollStartEventContent;
use matrix_sdk::send_queue::{LocalEcho, LocalEchoContent, RoomSendQueueUpdate};
use matrix_sdk_ui::Timeline;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use super::super::late_members::LateMembers;
use super::super::requests::{STEP, TOO_SLOW};
use crate::logsafe;
use crate::matrix::sdk_error::SdkResult;
use crate::model::{ItemRef, Message};
use crate::rt;

/// Said when a vote or an edit is still to be sent, and the poll is not ended for it.
const STILL_WAITING: &str =
    "your last vote or edit in it has not reached the server yet; try again later";

/// Our votes in polls, and edits of them, from the command to the send queue: each runs in a
/// task of its own, and may not be in the queue yet when an end given after it looks there.
#[derive(Default)]
pub(super) struct Changes(Vec<(String, watch::Receiver<()>)>);

impl Changes {
    /// A change of `poll` on its way to the send queue: it is there, or will not be, once
    /// what this returns is dropped.
    pub(super) fn begin(&mut self, poll: &str) -> watch::Sender<()> {
        self.0.retain(|(_, change)| change.has_changed().is_ok());
        let (on_its_way, change) = watch::channel(());
        self.0.push((poll.to_owned(), change));
        on_its_way
    }

    /// Those of `poll` that were given so far.
    pub(super) fn of(&self, poll: &str) -> Vec<watch::Receiver<()>> {
        let changes = self.0.iter().filter(|(of, _)| of == poll);
        changes.map(|(_, change)| change.clone()).collect()
    }
}

/// The polls that were ended here in this session, from the server's answer on. The end comes
/// back with a sync, but the SDK's timeline around an older message hears of no sync.
#[derive(Clone, Default)]
pub(super) struct Ended(watch::Sender<HashSet<String>>);

/// What an open timeline knows of [`Ended`].
pub(super) struct EndedRx(watch::Receiver<HashSet<String>>);

impl Ended {
    pub(super) fn add(&self, poll: String) {
        self.0.send_if_modified(|ended| ended.insert(poll));
    }

    pub(super) fn subscribe(&self) -> EndedRx {
        EndedRx(self.0.subscribe())
    }
}

impl EndedRx {
    /// Until another poll was ended.
    pub(super) async fn changed(&mut self) {
        if self.0.changed().await.is_err() {
            std::future::pending().await
        }
    }

    /// Shows the polls among `messages` that were ended as ended.
    pub(super) fn mark(&self, messages: &mut [Message]) {
        let ended = self.0.borrow();
        for message in messages {
            if let (Some(poll), Some(ItemRef::Event(id))) = (&mut message.poll, &message.item)
                && ended.contains(id)
            {
                poll.ended = true;
                poll.editable = false;
            }
        }
    }
}

/// Ends the poll `poll` in the room of `timeline`, after `before` ([`Changes::of`]).
pub(super) async fn end(
    timeline: &Timeline,
    poll: &EventId,
    before: Vec<watch::Receiver<()>>,
    late_members: &LateMembers,
) -> anyhow::Result<()> {
    let room = timeline.room();
    rt::timeout(STEP, until_sent(room, poll, before))
        .await
        .map_err(|_| anyhow::anyhow!(STILL_WAITING))??;
    let fallback = super::end_poll_fallback(timeline, poll).await;
    let content = UnstablePollEndEventContent::new(fallback, poll.to_owned());
    // The look at the members before this command was one for the send queue, which may be held.
    // This goes out now, and the wait may have been long.
    late_members.before_sending(room).await;
    let sent = rt::timeout(STEP, room.send(content))
        .await
        .map_err(|_| anyhow::anyhow!(TOO_SLOW))?;
    sent.map_err(|err| anyhow::anyhow!(logsafe::kind(&err).in_words()))?;
    Ok(())
}

/// Waits until the server has our votes in the poll `poll` and our edits of it: first those on
/// their way to the send queue (`before`), then those in it. One that the server refused for
/// good stays in the queue, and is not waited for.
async fn until_sent(
    room: &Room,
    poll: &EventId,
    before: Vec<watch::Receiver<()>>,
) -> anyhow::Result<()> {
    for mut change in before {
        // An error says that it was dropped.
        while change.changed().await.is_ok() {}
    }
    let queue = room.send_queue();
    // Listened to before the queue is read: what goes out in between is not missed.
    let (_, mut updates) = queue.subscribe().await.sdk()?;
    loop {
        let (echoes, _) = queue.subscribe().await.sdk()?;
        let waits: Vec<_> = echoes.iter().filter(|echo| changes(echo, poll)).collect();
        if waits.is_empty() {
            return Ok(());
        }
        // Until something leaves the queue.
        loop {
            match updates.recv().await {
                Ok(RoomSendQueueUpdate::SendError {
                    transaction_id,
                    is_recoverable: true,
                    ..
                }) if waits
                    .iter()
                    .any(|echo| echo.transaction_id == transaction_id) =>
                {
                    anyhow::bail!(STILL_WAITING);
                }
                Ok(
                    RoomSendQueueUpdate::SentEvent { .. }
                    | RoomSendQueueUpdate::CancelledLocalEvent { .. }
                    | RoomSendQueueUpdate::SendError { .. },
                )
                | Err(RecvError::Lagged(_)) => break,
                Ok(_) => {}
                Err(RecvError::Closed) => anyhow::bail!(STILL_WAITING),
            }
        }
    }
}

/// Whether `echo` is a vote in the poll `poll`, or an edit of it, that is still to be sent.
fn changes(echo: &LocalEcho, poll: &EventId) -> bool {
    let LocalEchoContent::Event {
        serialized_event,
        send_error: None,
        ..
    } = &echo.content
    else {
        return false;
    };
    let of = match serialized_event.deserialize() {
        Ok(AnyMessageLikeEventContent::UnstablePollResponse(vote)) => vote.relates_to.event_id,
        Ok(AnyMessageLikeEventContent::UnstablePollStart(
            UnstablePollStartEventContent::Replacement(edit),
        )) => edit.relates_to.event_id,
        _ => return false,
    };
    of == *poll
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::poll::unstable_start::ReplacementUnstablePollStartEventContent;
    use matrix_sdk::ruma::{EventId, RoomId};
    use serde_json::{Value, json};
    use tokio::sync::Semaphore;

    use super::super::tests::{fake_client_with_cache, live_timelines_of, timeline_where};
    use super::{Changes, Message, STILL_WAITING, UnstablePollStartEventContent, until_sent};
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixCmd, MatrixEvent};
    use crate::model::PollInfo;

    const ROOM: &str = "!poll:localhost";
    const POLL: &str = "$poll:localhost";
    const KIND: &str = "org.matrix.msc3381.poll";
    const BOB: &str = "@bob:localhost";
    const CAROL: &str = "@carol:localhost";

    /// What the server does with a vote or an end of ours.
    #[derive(Clone)]
    enum Does {
        Take,
        /// Takes it; its answer is on the way until there is a permit.
        Hold(Arc<Semaphore>),
        Refuse,
        /// The connection breaks.
        Cut,
    }

    #[derive(Clone)]
    struct Given {
        /// By how many milliseconds the server's clock is ahead of ours.
        ahead: i64,
        /// What the next sync tells of the room.
        news: Arc<Mutex<Vec<Value>>>,
        votes: Arc<Mutex<Does>>,
        ends: Arc<Mutex<Does>>,
    }

    impl Given {
        /// The time by the server's clock.
        fn now(&self) -> i64 {
            let now = crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .unwrap();
            now.as_millis() as i64 + self.ahead
        }

        fn tell(&self, kind: &str, id: &str, sender: &str, at: i64, content: Value) {
            self.news.lock().unwrap().push(json!({
                "type": kind, "event_id": id, "sender": sender, "origin_server_ts": at,
                "content": content,
            }));
        }

        /// Whether the next sync tells of an event of ours of this kind.
        fn tells(&self, kind: &str) -> bool {
            let news = self.news.lock().unwrap();
            news.iter()
                .any(|event| event["type"] == kind && event["sender"] == fake::ME)
        }

        /// `who` votes for the second answer, `at` by the server's clock.
        fn vote_of(&self, who: &str, at: i64) {
            let content = json!({
                "m.relates_to": { "rel_type": "m.reference", "event_id": POLL },
                "org.matrix.msc3381.poll.response": { "answers": ["b"] },
            });
            self.tell(
                &format!("{KIND}.response"),
                &format!("$vote{at}"),
                who,
                at,
                content,
            );
        }

        /// The server's answer to a vote or an end of ours, which it tells in the next sync
        /// if it takes it.
        fn answer(&self, kind: &str, request: &fake::Request) -> fake::Reply {
            let does = if kind.ends_with(".end") {
                &self.ends
            } else {
                &self.votes
            };
            let does = does.lock().unwrap().clone();
            let refused = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
            if matches!(does, Does::Refuse) {
                return fake::Reply::Status(403, refused.to_string());
            }
            if matches!(does, Does::Cut) {
                return fake::Reply::Cut;
            }
            let transaction = request.path.rsplit('/').next().unwrap();
            let id = format!("$sent-{transaction}");
            let content = serde_json::from_str(&request.body).unwrap();
            self.tell(kind, &id, fake::ME, self.now(), content);
            let news = &mut *self.news.lock().unwrap();
            news.last_mut().unwrap()["unsigned"] = json!({ "transaction_id": transaction });
            let answer = json!({ "event_id": id }).to_string();
            match does {
                Does::Hold(permits) => fake::Reply::Held(permits, answer),
                Does::Take | Does::Refuse | Does::Cut => fake::Reply::Json(answer),
            }
        }
    }

    /// A room, open, with a poll of ours in it in which bob has voted for the second of two
    /// answers a second ago, on a stand-in server.
    struct Stage {
        given: Given,
        server: fake::Server,
        client: matrix_sdk::Client,
        timelines: super::super::Timelines,
        events: crate::matrix::MatrixEventRx,
        _watches: (
            tokio::sync::watch::Sender<super::super::IgnoredSet>,
            tokio::sync::watch::Sender<u64>,
        ),
    }

    impl Stage {
        /// The room is open at its latest messages.
        async fn new(ahead: i64) -> Self {
            let mut stage = Self::closed(ahead).await;
            stage
                .handle(MatrixCmd::OpenRoom {
                    room_id: ROOM.to_owned(),
                    generation: 1,
                })
                .await;
            let poll = stage.poll_where(|poll| poll.answers[1].votes == 1).await;
            assert!(!poll.ended);
            stage
        }

        async fn closed(ahead: i64) -> Self {
            let given = Given {
                ahead,
                news: Arc::default(),
                votes: Arc::new(Mutex::new(Does::Take)),
                ends: Arc::new(Mutex::new(Does::Take)),
            };
            let answer = |id: &str| json!({ "id": id, "org.matrix.msc1767.text": id });
            let content = json!({
                "org.matrix.msc1767.text": "which",
                "org.matrix.msc3381.poll.start": {
                    "question": { "org.matrix.msc1767.text": "which" },
                    "kind": "org.matrix.msc3381.poll.disclosed",
                    "max_selections": 1,
                    "answers": [answer("a"), answer("b")],
                },
            });
            let begun = given.now() - 60_000;
            given.tell(&format!("{KIND}.start"), POLL, fake::ME, begun, content);
            given.vote_of(BOB, given.now() - 1_000);
            let state = fake::joined(false, vec![])["state"].clone();
            let answering = given.clone();
            let syncs = AtomicU64::new(0);
            let mut poll = given.news.lock().unwrap()[0].clone();
            poll["room_id"] = json!(ROOM);
            let around = json!({
                "event": poll, "events_before": [], "events_after": [], "state": [],
                "start": "before", "end": "after",
            });
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    let path = request.path.as_str();
                    if path.ends_with("/sync") {
                        let news = std::mem::take(&mut *answering.news.lock().unwrap());
                        let room = json!({
                            "state": state,
                            "timeline": { "events": news, "limited": false },
                        });
                        // One with a position the client has seen is not read.
                        let at = syncs.fetch_add(1, Ordering::SeqCst);
                        let sync = json!({
                            "next_batch": format!("s{at}"), "rooms": { "join": { ROOM: room } },
                        });
                        return Some(fake::Reply::Json(sync.to_string()));
                    }
                    if path.contains("/context/") {
                        return Some(fake::Reply::Json(around.to_string()));
                    }
                    if path.contains("/event/") {
                        return Some(fake::Reply::Json(poll.to_string()));
                    }
                    // The room is not encrypted: sending asks before it sends.
                    if request.method == "GET" && path.contains("/state/m.room.encryption") {
                        let none = json!({ "errcode": "M_NOT_FOUND", "error": "not found" });
                        return Some(fake::Reply::Status(404, none.to_string()));
                    }
                    let kind = path.split("/send/").nth(1)?.split('/').next()?;
                    kind.starts_with(KIND)
                        .then(|| answering.answer(kind, request))
                }),
            )
            .await;
            let client = fake_client_with_cache(&server.url).await;
            let left = crate::matrix::left::LeftRooms::default();
            let (timelines, events, watches) = live_timelines_of(client.clone(), &left);
            Self {
                given,
                server,
                client,
                timelines,
                events,
                _watches: watches,
            }
        }

        fn room(&self) -> matrix_sdk::Room {
            let room = <&RoomId>::try_from(ROOM).unwrap();
            self.client.get_room(room).unwrap()
        }

        async fn handle(&mut self, command: MatrixCmd) {
            self.timelines.handle(command).await;
        }

        async fn vote(&mut self, answer: &str) {
            self.handle(MatrixCmd::VotePoll {
                room_id: ROOM.to_owned(),
                poll_event_id: POLL.to_owned(),
                answers: vec![answer.to_owned()],
            })
            .await;
        }

        async fn end(&mut self) {
            self.handle(MatrixCmd::EndPoll {
                room_id: ROOM.to_owned(),
                poll_event_id: POLL.to_owned(),
            })
            .await;
        }

        /// How often the server was sent a vote (`response`) or an end (`end`).
        fn asked(&self, what: &str) -> usize {
            let sent = format!("/send/{KIND}.{what}/");
            let requests = self.server.requests();
            requests.iter().filter(|r| r.path.contains(&sent)).count()
        }

        async fn until_asked(&self, what: &str, times: usize) {
            let asked = async {
                while self.asked(what) < times {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let asked = tokio::time::timeout(Duration::from_secs(10), asked).await;
            asked.unwrap_or_else(|_| panic!("no {what} was sent"));
        }

        /// Until the server has taken a vote (`response`) or an end (`end`), and the client the
        /// sync that tells of it.
        async fn until_taken(&self, what: &str) {
            let kind = format!("{KIND}.{what}");
            let taken = async {
                while !self.given.tells(&kind) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let taken = tokio::time::timeout(Duration::from_secs(10), taken).await;
            taken.unwrap_or_else(|_| panic!("no {what} was taken"));
            self.sync().await;
        }

        async fn sync(&self) {
            self.client
                .sync_once(SyncSettings::default())
                .await
                .unwrap();
        }

        async fn poll_where(&mut self, ready: impl Fn(&PollInfo) -> bool) -> PollInfo {
            let messages = timeline_where(&mut self.events, ROOM, 1, |messages| {
                poll_of(messages).is_some_and(&ready)
            })
            .await;
            poll_of(&messages).unwrap().clone()
        }

        /// The poll in the room as it is once somebody has said `text` there.
        async fn poll_after(&mut self, text: &str) -> PollInfo {
            let content = json!({ "msgtype": "m.text", "body": text });
            let id = format!("${text}:localhost");
            self.given
                .tell("m.room.message", &id, BOB, self.given.now(), content);
            self.sync().await;
            let messages = timeline_where(&mut self.events, ROOM, 1, |messages| {
                messages.iter().any(|message| message.body == text)
            })
            .await;
            poll_of(&messages).unwrap().clone()
        }

        /// What the user is told that did not work.
        async fn failure(&mut self) -> String {
            let failed = async {
                loop {
                    if let MatrixEvent::ActionFailed(text) = self.events.recv().await.unwrap() {
                        return text;
                    }
                }
            };
            let failed = tokio::time::timeout(Duration::from_secs(15), failed).await;
            failed.expect("a failure is said")
        }
    }

    fn poll_of(messages: &[Message]) -> Option<&PollInfo> {
        messages.iter().find_map(|message| message.poll.as_ref())
    }

    fn votes(poll: &PollInfo) -> Vec<u32> {
        poll.answers.iter().map(|answer| answer.votes).collect()
    }

    /// This machine's clock is five seconds behind the server's, right, or ahead of it: the
    /// votes that count are those the server had before the end.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_a_poll_goes_by_the_servers_clock() {
        for ahead in [5_000, 0, -5_000] {
            let mut stage = Stage::new(ahead).await;
            stage.vote("b").await;
            stage.until_taken("response").await;
            stage.poll_where(|poll| votes(poll) == [0, 2]).await;

            stage.end().await;
            stage.until_taken("end").await;
            let poll = stage.poll_after("ended").await;
            assert!(poll.ended);
            assert_eq!(
                votes(&poll),
                [0, 2],
                "the server's clock is {ahead} ms ahead"
            );

            stage.given.vote_of(CAROL, stage.given.now() + 1);
            let poll = stage.poll_after("later").await;
            assert!(poll.ended);
            assert_eq!(votes(&poll), [0, 2], "too late, {ahead} ms ahead");
        }
    }

    /// The end is given right after a vote, which is still on its way.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_poll_that_is_ended_right_after_a_vote_in_it_counts_the_vote() {
        let mut stage = Stage::new(0).await;
        let permits = Arc::new(Semaphore::new(0));
        *stage.given.votes.lock().unwrap() = Does::Hold(permits.clone());
        stage.vote("b").await;
        let on_their_way = stage.timelines.poll_changes.of(POLL);
        assert_eq!(
            on_their_way.len(),
            1,
            "the vote is known before its task runs"
        );
        stage.end().await;
        stage.until_asked("response", 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(stage.asked("end"), 0, "the end does not overtake the vote");

        permits.add_permits(1);
        stage.until_taken("end").await;
        let poll = stage.poll_after("ended").await;
        assert!(poll.ended);
        assert_eq!(votes(&poll), [0, 2]);
        assert!(poll.answers[1].own);
    }

    /// The vote's task may be slower than the end's: what is not in the queue yet is waited
    /// for too.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_a_poll_waits_for_a_vote_on_its_way_to_the_queue() {
        let stage = Stage::new(0).await;
        let (room, poll) = (stage.room(), <&EventId>::try_from(POLL).unwrap());
        let mut changes = Changes::default();
        let _elsewhere = changes.begin("$other:localhost");
        let vote = changes.begin(POLL);
        let waits = until_sent(&room, poll, changes.of(POLL));
        tokio::pin!(waits);
        let early = tokio::time::timeout(Duration::from_millis(200), &mut waits).await;
        assert!(early.is_err(), "it waits for the vote");
        drop(vote);
        let done = tokio::time::timeout(Duration::from_secs(5), waits).await;
        done.expect("the vote is there").unwrap();
        changes.begin("$other:localhost");
        assert!(changes.of(POLL).is_empty(), "nothing is kept of the vote");
    }

    /// So that nobody reads other answers in a poll that has ended.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_a_poll_waits_for_an_edit_of_it() {
        let mut stage = Stage::new(0).await;
        let permits = Arc::new(Semaphore::new(0));
        *stage.given.votes.lock().unwrap() = Does::Hold(permits.clone());
        let answers = ["c".to_owned(), "d".to_owned()];
        let (block, _) = super::super::poll_start_block("or", &answers, true, 1).unwrap();
        let poll = EventId::parse(POLL).unwrap();
        let edit = ReplacementUnstablePollStartEventContent::new(block, poll);
        let edit = UnstablePollStartEventContent::Replacement(edit);
        let queue = stage.room().send_queue();
        queue.send(edit.into()).await.unwrap();
        stage.end().await;
        stage.until_asked("start", 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(stage.asked("end"), 0, "the end does not overtake the edit");

        permits.add_permits(1);
        stage.until_taken("end").await;
    }

    /// It is not on its way any more: it waits for the user, and holds up what the room's
    /// queue sends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_vote_that_the_server_refused_does_not_keep_the_poll_open() {
        let mut stage = Stage::new(0).await;
        *stage.given.votes.lock().unwrap() = Does::Refuse;
        stage.vote("b").await;
        stage.end().await;
        stage.until_taken("end").await;
        assert!(stage.poll_after("ended").await.ended);
        assert_eq!(stage.asked("response"), 1);
    }

    /// A vote of ours that cannot be sent for now would be lost to the poll with its end.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_poll_is_not_ended_while_a_vote_of_ours_cannot_be_sent() {
        let mut stage = Stage::new(0).await;
        *stage.given.votes.lock().unwrap() = Does::Cut;
        stage.vote("b").await;
        stage.end().await;
        let said = stage.failure().await;
        assert_eq!(said, format!("Could not end poll: {STILL_WAITING}"));
        assert_eq!(stage.asked("end"), 0);
        assert!(!stage.poll_after("later").await.ended);
    }

    /// A poll among older messages, opened from a search: the timeline around it hears of no
    /// sync.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_poll_among_older_messages_is_shown_as_ended_once_the_server_has_the_end() {
        let mut stage = Stage::closed(0).await;
        stage
            .timelines
            .handle(MatrixCmd::OpenEvent {
                room_id: ROOM.to_owned(),
                event_id: POLL.to_owned(),
                thread_root: None,
                generation: 1,
            })
            .await;
        let opened = stage.timelines.next_opened();
        let opened = tokio::time::timeout(Duration::from_secs(10), opened).await;
        stage.timelines.on_opened(opened.unwrap().unwrap()).await;
        assert!(!stage.poll_where(|_| true).await.ended);

        stage.end().await;
        let poll = stage.poll_where(|poll| poll.ended).await;
        assert!(!poll.editable);
        assert_eq!(stage.asked("end"), 1);
    }

    /// The poll stays open, the user is told, and can end it later.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_poll_whose_end_fails_stays_open_and_the_failure_is_said() {
        for (does, why) in [
            (Does::Refuse, "the server does not allow it"),
            (Does::Cut, "the server could not be reached"),
        ] {
            let mut stage = Stage::new(0).await;
            *stage.given.ends.lock().unwrap() = does;
            stage.end().await;
            let said = stage.failure().await;
            assert_eq!(said, format!("Could not end poll: {why}"));
            assert!(!stage.poll_after("later").await.ended, "{why}");

            *stage.given.ends.lock().unwrap() = Does::Take;
            stage.end().await;
            stage.until_taken("end").await;
            let poll = stage.poll_where(|poll| poll.ended).await;
            assert_eq!(votes(&poll), [0, 1]);
        }
    }
}
