//! Who logged in on a new device while a message waited.
//!
//! The key of a message goes to the devices that the SDK knows of. It hears of a new one from
//! the encryption sync, which goes on after an outage from where it was, and the server need not
//! say at once what changed meanwhile: Continuwuity (26.11) holds that answer until something
//! else happens, for the half minute of a long poll at most. What was written without a
//! connection goes out seconds after its return, and a device that is not known by then can
//! never read it.
//!
//! So before stopped send queues start again (`send_retry::Starter`), the app asks for the
//! devices of the people where something waits, and the queues start within [`ANSWER`],
//! whatever became of it. (The SDK asks as well, for people it has marked as changed, but as a
//! part of sending: without an answer the message is held back or fails, and in the browser
//! nothing ends the wait.) What is written once the queues go on has nobody asked for. What goes
//! out past the queues asks for its own room ([`LateDevices::ask_room`], see `direct`).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId};
use matrix_sdk::{Client, Room, RoomMemberships};

use super::crypto_handle::{CryptoHandle, PEOPLE_AT_ONCE};
use super::late_members::may_be_encrypted;
use crate::crash::catch_unwind_future;
use crate::time::Instant;

/// How long stopped queues wait at most for the devices of the people in their rooms.
pub(super) const ANSWER: Duration = Duration::from_secs(4);
/// How many people are asked for at most: four requests, all on their way at once, so that one
/// question takes no longer than an answer does.
const PEOPLE: usize = 4 * PEOPLE_AT_ONCE;

#[derive(Clone, Default)]
pub(super) struct LateDevices {
    crypto: CryptoHandle,
    /// The worker's write fence.
    fenced: Arc<AtomicBool>,
    /// [`ANSWER`] (less in a test).
    answer: Duration,
}

impl LateDevices {
    pub(super) fn new(crypto: CryptoHandle, fenced: Arc<AtomicBool>) -> Self {
        Self {
            crypto,
            fenced,
            answer: ANSWER,
        }
    }

    pub(super) fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
    }

    /// Before the queues of the rooms start in which something is `waiting`: asks for the
    /// devices of the people there, for all rooms at once. A room whose queue runs has nobody
    /// asked for (a message that the server refused lies in it for good).
    pub(super) async fn ask(&self, client: &Client, waiting: &[OwnedRoomId]) {
        let stopped = |room: &Room| may_be_encrypted(room) && !room.send_queue().is_enabled();
        let rooms = waiting.iter().filter_map(|room| client.get_room(room));
        let rooms: Vec<Room> = rooms.filter(stopped).collect();
        if !rooms.is_empty() && !self.is_fenced() {
            // (The queues start all the same if that panics.)
            let _panicked = catch_unwind_future(Box::pin(self.ask_in(client, &rooms, None))).await;
        }
    }

    /// Before something goes out in `room` past its send queue, whatever that does: asks for the
    /// devices of the people there, until `until` at the latest. Whether the server told all of
    /// them.
    pub(super) async fn ask_room(&self, room: &Room, until: Instant) -> bool {
        if self.is_fenced() {
            return false;
        }
        let (client, rooms) = (room.client(), std::slice::from_ref(room));
        // (What is sent goes all the same if that panics.)
        let asking = catch_unwind_future(Box::pin(self.ask_in(&client, rooms, Some(until))));
        asking.await.unwrap_or(false)
    }

    /// Asks for those whose devices the SDK follows (it asks for others by itself), from the
    /// smallest room on: where few are, each counts. Where we are alone it asks for us, who may
    /// have a new device, too. Whether all of it was answered, `by` then if that is before
    /// [`ANSWER`] is over.
    async fn ask_in(&self, client: &Client, rooms: &[Room], by: Option<Instant>) -> bool {
        let until = Instant::now() + self.answer;
        let until = by.map_or(until, |by| by.min(until));
        let (followed, store) = (self.crypto.followed().await, client.state_store());
        let mut people: Vec<Vec<OwnedUserId>> = Vec::new();
        for room in rooms {
            let members = store.get_user_ids(room.room_id(), RoomMemberships::ACTIVE);
            let mut members = members.await.unwrap_or_default();
            members.retain(|person| followed.contains(person));
            if !members.is_empty() {
                people.push(members);
            }
        }
        people.sort_by_key(Vec::len);
        let mut seen = HashSet::new();
        let people = people.into_iter().flatten();
        let people = people.filter(|person| seen.insert(person.clone()));
        let people: Vec<_> = people.take(PEOPLE).collect();
        let asking = self
            .crypto
            .ask_for_devices(client, &people, until, || self.is_fenced());
        let told = asking.await;
        if let Err(why) = told {
            tracing::warn!(%why, "messages go out without news of all devices");
        }
        told.is_ok()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod tests {
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{RoomId, UserId, device_id, user_id};
    use matrix_sdk_base::crypto::OlmMachine;
    use matrix_sdk_ui::RoomListService;
    use serde_json::{Value, json};

    use super::*;
    use crate::matrix::crypto_handle::tests::{client_at, them};
    use crate::matrix::send_retry::Starter;
    use crate::matrix::spaces::fake;

    /// A room with these people and us in it.
    pub(in crate::matrix) fn room_of(encrypted: bool, people: &[&UserId]) -> Value {
        let joins = |person: &&UserId| {
            let content = json!({ "membership": "join" });
            let mut event = fake::state("m.room.member", person.as_str(), content);
            event["sender"] = json!(person);
            event
        };
        let mut state: Vec<_> = people.iter().map(joins).collect();
        if encrypted {
            let content = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
            state.insert(0, fake::state("m.room.encryption", "", content));
        }
        fake::joined(false, state)
    }

    pub(in crate::matrix) type Answer = Box<dyn Fn(&fake::Request) -> fake::Reply + Send + Sync>;

    pub(in crate::matrix) struct Stage {
        pub(in crate::matrix) server: fake::Server,
        pub(in crate::matrix) client: Client,
        machine: OlmMachine,
        pub(in crate::matrix) devices: LateDevices,
        pub(in crate::matrix) fence: Arc<AtomicBool>,
    }

    impl Stage {
        /// Our client in `rooms`, whose queues are stopped, at a server that answers a question
        /// about devices with `answer` from then on.
        pub(in crate::matrix) async fn new(rooms: Value, answer: Answer) -> Self {
            let there = Arc::new(AtomicBool::new(false));
            let is_there = there.clone();
            let server = fake::Server::answering(
                json!({ "join": rooms }),
                Box::new(move |request| {
                    if request.path.contains("/state/m.room.encryption") {
                        let no = json!({ "errcode": "M_NOT_FOUND", "error": "no" });
                        Some(fake::Reply::Status(404, no.to_string()))
                    } else if !request.path.ends_with("/keys/query") {
                        None
                    } else if is_there.load(Ordering::SeqCst) {
                        Some(answer(request))
                    } else {
                        Some(nobody_has_any())
                    }
                }),
            )
            .await;
            let me = UserId::parse(fake::ME).unwrap();
            let (client, crypto, machine) = client_at(&server.url, &me, device_id!("OURS")).await;
            client.sync_once(SyncSettings::default()).await.unwrap();
            client.send_queue().set_enabled(false).await;
            there.store(true, Ordering::SeqCst);
            let fence = Arc::new(AtomicBool::new(false));
            let devices = LateDevices::new(crypto, fence.clone());
            Self {
                server,
                client,
                machine,
                devices,
                fence,
            }
        }

        /// Whom the server was asked for, in each question since its request number `from`.
        pub(in crate::matrix) fn asked(&self, from: usize) -> Vec<Vec<String>> {
            let requests = self.server.requests();
            let questions = requests[from..]
                .iter()
                .filter(|request| request.path.ends_with("/keys/query"));
            let people = questions.map(|request| {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                let people = body["device_keys"].as_object().unwrap();
                people.keys().cloned().collect()
            });
            people.collect()
        }

        async fn until_asked(&self, from: usize) {
            for _ in 0..500 {
                if !self.asked(from).is_empty() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("nobody was asked for");
        }

        /// What starts queues, with `answer` as the wait for one.
        async fn starter(&self, answer: Duration) -> Starter {
            let list = RoomListService::new(self.client.clone()).await.unwrap();
            let devices = LateDevices {
                answer,
                ..self.devices.clone()
            };
            let (list, patience) = (Arc::new(list), Duration::from_millis(50));
            let client = self.client.clone();
            Starter::new(client, list, Default::default(), devices, patience)
        }

        /// The send queue of `room`, which is stopped, with a message in it.
        async fn queue(&self, room: &RoomId) -> matrix_sdk::send_queue::RoomSendQueue {
            let queue = self.client.get_room(room).unwrap().send_queue();
            let hello = RoomMessageEventContent::text_plain("hello");
            queue.send(hello.into()).await.unwrap();
            queue
        }
    }

    /// Starts every queue, or those of `rooms`.
    fn start(starter: Starter, all: bool, rooms: Vec<OwnedRoomId>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            if all {
                starter.every_queue().await;
            } else {
                starter.queues_of(rooms).await;
            }
        })
    }

    pub(in crate::matrix) fn nobody_has_any() -> fake::Reply {
        fake::Reply::Json(json!({ "device_keys": {} }).to_string())
    }

    fn id(name: &str) -> OwnedRoomId {
        RoomId::parse(format!("!{name}:localhost")).unwrap()
    }

    fn many(count: usize) -> Vec<OwnedUserId> {
        let names = (0..count).map(|n| format!("@p{n}:localhost"));
        names.map(|name| UserId::parse(name).unwrap()).collect()
    }

    /// Who is asked for: the people in all the rooms together, us too, each once, where a queue
    /// is stopped and the messages are encrypted, or may be. Nobody else, and nobody behind the
    /// fence.
    #[tokio::test]
    async fn those_are_asked_for_who_are_where_something_waits_in_a_stopped_queue() {
        let people = many(6);
        let people: Vec<&UserId> = people.iter().map(|person| &**person).collect();
        let stage = Stage::new(
            json!({
                "!one:localhost": room_of(true, &people[..2]),
                "!two:localhost": room_of(true, &people[1..3]),
                "!runs:localhost": room_of(true, &people[3..4]),
                "!plain:localhost": room_of(false, &people[4..5]),
                "!maybe:localhost": room_of(false, &people[5..]),
                "!alone:localhost": room_of(true, &[]),
            }),
            Box::new(|_| nobody_has_any()),
        )
        .await;
        // (The SDK follows those in encrypted rooms by itself.)
        let others = people[4..].iter().copied();
        stage.machine.update_tracked_users(others).await.unwrap();
        let room = |name| stage.client.get_room(&id(name)).unwrap();
        room("runs").send_queue().set_enabled(true);
        let known = room("plain").latest_encryption_state().await.unwrap();
        assert!(!known.is_encrypted() && !known.is_unknown());
        assert!(room("maybe").encryption_state().is_unknown());

        let ask = async |rooms: &[&str]| {
            let rooms: Vec<_> = rooms.iter().map(|name| id(name)).collect();
            let from = stage.server.requests().len();
            stage.devices.ask(&stage.client, &rooms).await;
            stage.asked(from)
        };
        let all = ["one", "two", "runs", "plain", "maybe", "alone"];
        let mut wanted: Vec<_> = [0, 1, 2, 5].map(|n| people[n].to_string()).into();
        wanted.insert(0, fake::ME.to_owned());
        wanted.sort();
        assert_eq!(ask(&all).await, [wanted]);
        assert_eq!(ask(&["runs", "plain"]).await.len(), 0);
        assert_eq!(ask(&["alone"]).await, [[fake::ME]]);
        stage.fence.store(true, Ordering::SeqCst);
        assert_eq!(ask(&all).await.len(), 0, "behind the fence");
    }

    /// What goes out past the send queue of its room does not depend on that: the people there are
    /// asked for whether it runs or not. Whether the server told is said, and nobody is waited for
    /// any longer than the caller can.
    #[tokio::test]
    async fn one_room_is_asked_for_whatever_its_send_queue_does() {
        use fake::Reply;

        for (answer, told) in [
            (nobody_has_any as fn() -> Reply, true),
            (|| Reply::Status(400, "{}".to_owned()), false),
            (|| Reply::Never, false),
        ] {
            let them = user_id!("@them:localhost");
            let rooms = json!({ "!r:localhost": room_of(true, &[them]) });
            let stage = Stage::new(rooms, Box::new(move |_| answer())).await;
            let room = stage.client.get_room(&id("r")).unwrap();
            for runs in [false, true] {
                room.send_queue().set_enabled(runs);
                let from = stage.server.requests().len();
                let started = Instant::now();
                let asked = stage
                    .devices
                    .ask_room(&room, started + Duration::from_secs(1));
                assert_eq!(asked.await, told, "{runs}");
                assert!(started.elapsed() < Duration::from_secs(3));
                assert_eq!(stage.asked(from), [[fake::ME, them.as_str()]], "{runs}");
            }
            stage.fence.store(true, Ordering::SeqCst);
            let from = stage.server.requests().len();
            assert!(!stage.devices.ask_room(&room, Instant::now() + ANSWER).await);
            assert_eq!(stage.asked(from).len(), 0, "behind the fence");
        }
    }

    /// 250 in one request, as the SDK does, and four requests. Whoever is in a small room is
    /// among them.
    #[tokio::test]
    async fn no_more_than_a_thousand_people_are_asked_for_and_those_in_small_rooms_first() {
        let people = many(1_100);
        let people: Vec<&UserId> = people.iter().map(|person| &**person).collect();
        let stage = Stage::new(
            json!({
                "!big:localhost": room_of(true, &people[..1_097]),
                "!small:localhost": room_of(true, &people[1_097..]),
            }),
            Box::new(|_| nobody_has_any()),
        )
        .await;
        let from = stage.server.requests().len();
        let rooms = [id("big"), id("small")];
        stage.devices.ask(&stage.client, &rooms).await;
        let asked = stage.asked(from);
        let counts: Vec<_> = asked.iter().map(Vec::len).collect();
        assert_eq!(counts, [250; 4]);
        let mut asked = asked.concat();
        asked.sort();
        asked.dedup();
        assert_eq!(asked.len(), PEOPLE);
        for person in &people[1_097..] {
            assert!(asked.contains(&person.to_string()));
        }
    }

    /// A device that the server tells of is known from then on, also when another part of the
    /// question fails or has no answer in time. Not if the fence went up meanwhile.
    #[tokio::test]
    async fn each_answer_that_comes_is_kept_unless_the_fence_is_up_by_then() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Rest {
            Refused,
            Late,
            Fence,
        }
        for rest in [Rest::Refused, Rest::Late, Rest::Fence] {
            let them = them().await;
            let told = them.published().to_string();
            let mut people = many(400);
            people.insert(0, them.user.to_owned());
            let people: Vec<&UserId> = people.iter().map(|person| &**person).collect();
            let fence: Arc<std::sync::OnceLock<Arc<AtomicBool>>> = Arc::default();
            let raised = fence.clone();
            let mut stage = Stage::new(
                json!({ "!r:localhost": room_of(true, &people) }),
                Box::new(move |request| {
                    if rest == Rest::Fence {
                        raised.get().unwrap().store(true, Ordering::SeqCst);
                    }
                    if request.body.contains("@them:localhost") {
                        // (After the refusal of the other part.)
                        fake::Reply::Late(told.clone())
                    } else if rest == Rest::Refused {
                        fake::Reply::Status(400, "{}".to_owned())
                    } else {
                        fake::Reply::Never
                    }
                }),
            )
            .await;
            fence.set(stage.fence.clone()).unwrap();
            stage.devices.answer = Duration::from_secs(1);
            let from = stage.server.requests().len();
            stage.devices.ask(&stage.client, &[id("r")]).await;
            assert_eq!(stage.asked(from).len(), 2, "{rest:?}");
            let known = stage.machine.get_user_devices(them.user, None).await;
            let known = known.unwrap().keys().count();
            assert_eq!(known, usize::from(rest != Rest::Fence), "{rest:?}");
        }
    }

    /// All queues stand still for one question at most, and start however it ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_queues_start_however_the_question_about_devices_ends() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            Answered,
            Refused,
            Late,
            Cut,
            Panic,
        }
        let ends = [End::Answered, End::Refused, End::Late, End::Cut, End::Panic];
        for (end, all) in ends.into_iter().flat_map(|end| [(end, true), (end, false)]) {
            let them = user_id!("@them:localhost");
            let stage = Stage::new(
                json!({
                    "!a:localhost": room_of(true, &[them]),
                    "!b:localhost": room_of(true, &[them]),
                }),
                Box::new(move |_| match end {
                    End::Answered | End::Panic => nobody_has_any(),
                    End::Refused => fake::Reply::Status(400, "{}".to_owned()),
                    End::Cut => fake::Reply::Cut,
                    End::Late => fake::Reply::Never,
                }),
            )
            .await;
            let queues = [stage.queue(&id("a")).await, stage.queue(&id("b")).await];
            let answer = match end {
                // (There is no such moment, which panics.)
                End::Panic => Duration::MAX,
                End::Late => Duration::from_secs(1),
                _ => Duration::from_secs(60),
            };
            let starter = stage.starter(answer).await;
            let from = stage.server.requests().len();
            let start = start(starter, all, vec![id("a"), id("b")]);
            if end != End::Panic {
                stage.until_asked(from).await;
            }
            if end == End::Late {
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(queues.iter().all(|queue| !queue.is_enabled()));
                assert_eq!(stage.asked(from).len(), 1, "one question for both rooms");
            }
            let start = tokio::time::timeout(Duration::from_secs(10), start).await;
            start.expect("it goes on").unwrap();
            // (A queue that cannot reach the server stops again, but not that soon.)
            let on = queues.iter().all(|queue| queue.is_enabled());
            assert!(on, "{end:?}, all: {all}");
        }
    }

    /// The fence may go up before the session loop sees it, and be gone again by then. What
    /// `ResumeSync` has started after that is every queue.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_queue_starts_behind_the_fence_and_each_does_once_it_is_gone() {
        for (all, early) in [(true, true), (true, false), (false, true), (false, false)] {
            let them = user_id!("@them:localhost");
            let stage = Stage::new(
                json!({ "!r:localhost": room_of(true, &[them]) }),
                Box::new(|_| fake::Reply::Never),
            )
            .await;
            let queue = stage.queue(&id("r")).await;
            let starter = stage.starter(Duration::from_millis(500)).await;
            let from = stage.server.requests().len();
            stage.fence.store(early, Ordering::SeqCst);
            let start = start(starter.clone(), all, vec![id("r")]);
            if !early {
                stage.until_asked(from).await;
                stage.fence.store(true, Ordering::SeqCst);
            }
            start.await.unwrap();
            assert!(!queue.is_enabled(), "all: {all}, early: {early}");
            stage.fence.store(false, Ordering::SeqCst);
            starter.every_queue().await;
            assert!(queue.is_enabled(), "all: {all}, early: {early}");
        }
    }
}
