//! Who logged in on a new device while a message waited.
//!
//! The key of a message goes to the devices that the SDK knows of. It hears of a new one from
//! the encryption sync, which goes on after an outage from where it was, and the server need not
//! say at once what changed meanwhile: Continuwuity (26.11) holds that answer until something
//! else happens, for the half minute of a long poll at most. What was written without a
//! connection goes out seconds after its return, and a device that is not known by then can
//! never read it.
//!
//! So after an outage the app asks for the devices of the people where something waits, before that
//! goes out, and it goes within [`ANSWER`], whatever became of it (`outbox`). (The SDK asks as well,
//! for people it has marked as changed, but as a part of sending: without an answer the message is
//! held back or fails, and in the browser nothing ends the wait.) A room in which something is
//! written later is asked about then, once in each outage. What goes out past the queues asks for its
//! own room ([`LateDevices::ask_room`], see `direct`).
//!
//! The SDK keeps an answer in its store. In the browser another page may have that by the time it
//! comes, and knows of newer devices. So nobody asks while the write fence is up, and whoever has
//! asked gives up when it goes up ([`Devices::Fenced`]): the question has to be asked again once it is
//! down.

use std::collections::HashSet;
use std::time::Duration;

use matrix_sdk::ruma::OwnedRoomId;
use matrix_sdk::{Client, Room, RoomMemberships};
use tokio::sync::watch;

use super::crypto_handle::{CryptoHandle, PEOPLE_AT_ONCE};
use super::fence::WentUp;
use super::late_members::may_be_encrypted;
use super::outbox::Devices;
use crate::crash::catch_unwind_future;
use crate::logsafe::Why;
use crate::time::Instant;

/// How long a room waits at most for the devices of the people in it.
pub(super) const ANSWER: Duration = Duration::from_secs(4);
/// How many people are asked for at most: four requests, all on their way at once, so that one
/// question takes no longer than an answer does.
const PEOPLE: usize = 4 * PEOPLE_AT_ONCE;

#[derive(Clone)]
pub(super) struct LateDevices {
    crypto: CryptoHandle,
    /// Whether the worker's write fence is up.
    fence: watch::Receiver<bool>,
    /// [`ANSWER`] (less in a test).
    answer: Duration,
}

/// For what is used without a session: it knows of nobody, and its fence stays down.
impl Default for LateDevices {
    fn default() -> Self {
        Self {
            crypto: CryptoHandle::default(),
            fence: watch::channel(false).1,
            answer: Duration::ZERO,
        }
    }
}

impl LateDevices {
    pub(super) fn new(crypto: CryptoHandle, fence: watch::Receiver<bool>) -> Self {
        Self {
            crypto,
            fence,
            answer: ANSWER,
        }
    }

    /// An answer may take this long.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn that_waits(self, answer: Duration) -> Self {
        Self { answer, ..self }
    }

    /// The same behind another fence.
    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn behind(self, fence: watch::Receiver<bool>) -> Self {
        Self { fence, ..self }
    }

    /// Before something goes out in `room` past its send queue, whatever that does: asks for the
    /// devices of the people there, until `until` at the latest.
    pub(super) async fn ask_room(&self, room: &Room, until: Instant) -> Devices {
        let asking = self.ask_about(std::slice::from_ref(room), Some(until));
        // (What is sent goes all the same if that panics.)
        let answers = catch_unwind_future(Box::pin(asking)).await;
        let answers = answers.unwrap_or_default();
        // (There is one for each room.)
        answers
            .first()
            .map_or(Devices::LeftOut, |(_, answer)| *answer)
    }

    /// Asks for the devices of the people in `rooms`, for all of them at once, until [`ANSWER`] is
    /// over, or `by` then if that is before. Says of which rooms the server told what.
    pub(super) async fn ask_about(
        &self,
        rooms: &[Room],
        by: Option<Instant>,
    ) -> Vec<(Vec<OwnedRoomId>, Devices)> {
        let fence = WentUp::from_now(&self.fence);
        let is_encrypted = |room: &&Room| may_be_encrypted(room);
        let (encrypted, plain): (Vec<_>, Vec<_>) = rooms.iter().partition(is_encrypted);
        // (What is said there can be read by everybody.)
        let mut answers = vec![(ids(&plain), Devices::Known)];
        if let Some(client) = encrypted.first().map(|room| room.client()) {
            if fence.is_so() {
                answers.push((ids(&encrypted), Devices::Fenced));
            } else {
                answers.extend(self.ask_in(&client, &encrypted, by, &fence).await);
            }
        }
        answers.retain(|(rooms, _)| !rooms.is_empty());
        answers
    }

    /// Asks for those whose devices the SDK follows (it asks for others by itself), from the
    /// smallest room on: where few are, each counts. Where we are alone it asks for us, who may
    /// have a new device, too.
    async fn ask_in(
        &self,
        client: &Client,
        rooms: &[&Room],
        by: Option<Instant>,
        fence: &WentUp,
    ) -> [(Vec<OwnedRoomId>, Devices); 2] {
        let whole = Instant::now() + self.answer;
        let until = by.map_or(whole, |by| by.min(whole));
        let (followed, store) = (self.crypto.followed().await, client.state_store());
        let (mut in_rooms, mut left_out) = (Vec::new(), Vec::new());
        for room in rooms {
            let id = room.room_id().to_owned();
            let members = store.get_user_ids(&id, RoomMemberships::ACTIVE).await;
            let mut members = members.unwrap_or_default();
            if members.is_empty() {
                // (We are in there, so this says that nobody knows who is.)
                left_out.push(id);
                continue;
            }
            members.retain(|person| followed.contains(person));
            in_rooms.push((id, members));
        }
        in_rooms.sort_by_key(|(_, members)| members.len());
        let (mut seen, mut people, mut asked) = (HashSet::new(), Vec::new(), Vec::new());
        for (room, members) in in_rooms {
            // If this one has too many by itself, another question would bring no more than this does.
            let is_first = people.is_empty();
            let mut has_all = true;
            for person in members {
                if seen.contains(&person) {
                    continue;
                }
                if people.len() < PEOPLE {
                    seen.insert(person.clone());
                    people.push(person);
                } else {
                    has_all = false;
                }
            }
            if has_all || is_first {
                asked.push(room);
            } else {
                left_out.push(room);
            }
        }
        let told = if people.is_empty() {
            Ok(())
        } else {
            let asking = self.crypto.ask_for_devices(client, &people, until, fence);
            asking.await
        };
        if fence.is_so() {
            // What came after it went up was not kept, whatever the server said. The rooms that were left
            // out are asked about anew, too: that is for this message, and not for the next.
            asked.append(&mut left_out);
            return [(asked, Devices::Fenced), (left_out, Devices::LeftOut)];
        }
        let told = match told {
            Ok(()) => Devices::Known,
            Err(why) => {
                tracing::warn!(%why, "messages go out without news of all devices");
                let answer = without_an_answer(why);
                // Whoever asks had less time than an answer may take: that says nothing of the server.
                if answer == Devices::Silent && until < whole {
                    Devices::LeftOut
                } else {
                    answer
                }
            }
        };
        [(asked, told), (left_out, Devices::LeftOut)]
    }
}

fn ids(rooms: &[&Room]) -> Vec<OwnedRoomId> {
    rooms.iter().map(|room| room.room_id().to_owned()).collect()
}

/// What to make of it that an answer is missing. (Where the server refused, or the answer could not
/// be kept, another question would bring no more.)
fn without_an_answer(why: Why) -> Devices {
    match why {
        why if why.timed_out() => Devices::Silent,
        Why::Network(_) => Devices::NoNetwork,
        Why::Http { .. } | Why::Io(_) | Why::Word(_) => Devices::LeftOut,
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use futures::stream::{self, StreamExt as _};
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk::ruma::{OwnedUserId, RoomId, UserId, device_id, user_id};
    use matrix_sdk_base::crypto::OlmMachine;
    use serde_json::{Value, json};
    use tokio::sync::Semaphore;

    use super::*;
    use crate::matrix::crypto_handle::tests::{Side, client_at, them};
    use crate::matrix::matrix_event_channel;
    use crate::matrix::outbox::{Input, Keeper, Manner, People};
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
        pub(in crate::matrix) fence: watch::Sender<bool>,
    }

    impl Stage {
        /// Our client in `rooms`, whose queues are off, at a server that answers a question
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
                    } else if request.path.ends_with("/members") {
                        Some(fake::Reply::Json(json!({ "chunk": [] }).to_string()))
                    } else if request.path.contains("/send/") {
                        Some(fake::Reply::Json(
                            json!({ "event_id": "$sent" }).to_string(),
                        ))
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
            let fence = watch::Sender::new(false);
            let devices = LateDevices::new(crypto, fence.subscribe());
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

        async fn until(&self, what: &str, there: impl Fn() -> bool) {
            for _ in 0..3000 {
                if there() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting for {what}");
        }

        /// How many messages the server got in the rooms.
        fn sent(&self) -> usize {
            let requests = self.server.requests();
            let sent = |request: &&fake::Request| request.path.contains("/send/m.room.encrypted/");
            requests.iter().filter(sent).count()
        }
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

    /// Who is asked for: the people in all the rooms together, us too, each once, where the messages are
    /// encrypted, or may be. Nobody else, and nobody behind the fence.
    #[tokio::test]
    async fn those_are_asked_for_who_are_in_rooms_whose_messages_may_be_encrypted() {
        let people = many(5);
        let people: Vec<&UserId> = people.iter().map(|person| &**person).collect();
        let stage = Stage::new(
            json!({
                "!one:localhost": room_of(true, &people[..2]),
                "!two:localhost": room_of(true, &people[1..3]),
                "!plain:localhost": room_of(false, &people[3..4]),
                "!maybe:localhost": room_of(false, &people[4..]),
                "!alone:localhost": room_of(true, &[]),
            }),
            Box::new(|_| nobody_has_any()),
        )
        .await;
        // (The SDK follows those in encrypted rooms by itself.)
        let others = people[3..].iter().copied();
        stage.machine.update_tracked_users(others).await.unwrap();
        let room = |name: &str| stage.client.get_room(&id(name)).unwrap();
        let known = room("plain").latest_encryption_state().await.unwrap();
        assert!(!known.is_encrypted() && !known.is_unknown());
        assert!(room("maybe").encryption_state().is_unknown());

        let ask = async |rooms: &[&str]| {
            let rooms: Vec<_> = rooms.iter().map(|name| room(name)).collect();
            let from = stage.server.requests().len();
            stage.devices.ask_about(&rooms, None).await;
            stage.asked(from)
        };
        let all = ["one", "two", "plain", "maybe", "alone"];
        let mut wanted: Vec<_> = [0, 1, 2, 4].map(|n| people[n].to_string()).into();
        wanted.insert(0, fake::ME.to_owned());
        wanted.sort();
        assert_eq!(ask(&all).await, [wanted]);
        assert_eq!(ask(&["plain"]).await.len(), 0);
        assert_eq!(ask(&["alone"]).await, [[fake::ME]]);
        stage.fence.send_replace(true);
        assert_eq!(ask(&all).await.len(), 0, "behind the fence");
    }

    /// What goes out past the send queue of its room does not depend on that: the people there are
    /// asked for whether it runs or not. What came of it is said, and nobody is waited for any longer
    /// than the caller can. That is less than an answer may take, so it does not say that the server
    /// was silent.
    #[tokio::test]
    async fn one_room_is_asked_for_whatever_its_send_queue_does() {
        use fake::Reply;

        for (answer, told) in [
            (nobody_has_any as fn() -> Reply, Devices::Known),
            (|| Reply::Status(400, "{}".to_owned()), Devices::LeftOut),
            (|| Reply::Never, Devices::LeftOut),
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
            stage.fence.send_replace(true);
            let from = stage.server.requests().len();
            let asked = stage.devices.ask_room(&room, Instant::now() + ANSWER);
            assert_eq!(asked.await, Devices::Fenced);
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
        let rooms = [id("big"), id("small")].map(|id| stage.client.get_room(&id).unwrap());
        let answers = stage.devices.ask_about(&rooms, None).await;
        let of_each = [
            (vec![id("small")], Devices::Known),
            (vec![id("big")], Devices::LeftOut),
        ];
        assert_eq!(answers, of_each);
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
        // By itself the big one gets as many as it ever will.
        let answers = stage.devices.ask_about(&rooms[..1], None).await;
        assert_eq!(answers, [(vec![id("big")], Devices::Known)]);
    }

    /// Then as many as may be are asked for in the smaller one, and what came of that is said of it,
    /// also if it is nothing.
    #[tokio::test]
    async fn of_two_rooms_with_more_than_a_thousand_people_one_is_asked_about() {
        let people = many(1_100);
        let people: Vec<&UserId> = people.iter().map(|person| &**person).collect();
        for (answer, told) in [
            (nobody_has_any as fn() -> fake::Reply, Devices::Known),
            (|| fake::Reply::Never, Devices::Silent),
        ] {
            let mut stage = Stage::new(
                json!({
                    "!bigger:localhost": room_of(true, &people),
                    "!big:localhost": room_of(true, &people[..1_050]),
                }),
                Box::new(move |_| answer()),
            )
            .await;
            stage.devices.answer = Duration::from_secs(1);
            let from = stage.server.requests().len();
            let rooms = [id("bigger"), id("big")].map(|id| stage.client.get_room(&id).unwrap());
            let answers = stage.devices.ask_about(&rooms, None).await;
            let of_each = [
                (vec![id("big")], told),
                (vec![id("bigger")], Devices::LeftOut),
            ];
            assert_eq!(answers, of_each);
            assert_eq!(stage.asked(from).concat().len(), PEOPLE);
        }
    }

    /// We are in it, so somebody is. That nothing is known of them is no answer of the server's.
    #[tokio::test]
    async fn a_room_of_which_nobody_knows_who_is_in_it_does_not_count_as_asked_about() {
        let mut unknown = room_of(true, &[]);
        let state = unknown["state"]["events"].as_array_mut().unwrap();
        state.retain(|event| event["type"] != "m.room.member");
        let stage = Stage::new(
            json!({
                "!unknown:localhost": unknown,
                "!one:localhost": room_of(true, &[user_id!("@them:localhost")]),
            }),
            Box::new(|_| nobody_has_any()),
        )
        .await;
        let rooms = [id("unknown"), id("one")].map(|id| stage.client.get_room(&id).unwrap());
        let of_each = [
            (vec![id("one")], Devices::Known),
            (vec![id("unknown")], Devices::LeftOut),
        ];
        assert_eq!(stage.devices.ask_about(&rooms, None).await, of_each);
        // Nor is there anybody to ask for where it is the only one.
        let from = stage.server.requests().len();
        let of_it = [(vec![id("unknown")], Devices::LeftOut)];
        assert_eq!(stage.devices.ask_about(&rooms[..1], None).await, of_it);
        assert!(stage.asked(from).is_empty());
    }

    /// Whoever waits for the devices has to know whether to ask again, and for which rooms.
    #[tokio::test]
    async fn of_each_room_it_is_said_what_the_server_told_of_it() {
        use fake::Reply;

        type Answers = fn() -> Reply;
        for (answer, told) in [
            (nobody_has_any as Answers, Devices::Known),
            (|| Reply::Status(400, "{}".to_owned()), Devices::LeftOut),
            (|| Reply::Cut, Devices::NoNetwork),
            (|| Reply::Never, Devices::Silent),
        ] {
            for fence_goes_up in [false, true] {
                let fence: Arc<OnceLock<watch::Sender<bool>>> = Arc::default();
                let raised = fence.clone();
                let mut stage = Stage::new(
                    json!({
                        "!one:localhost": room_of(true, &[user_id!("@them:localhost")]),
                        "!two:localhost": room_of(true, &[]),
                        "!plain:localhost": room_of(false, &[]),
                    }),
                    Box::new(move |_| {
                        if fence_goes_up {
                            raised.get().unwrap().send_replace(true);
                        }
                        answer()
                    }),
                )
                .await;
                fence.set(stage.fence.clone()).unwrap();
                stage.devices.answer = Duration::from_secs(1);
                let room = |name| stage.client.get_room(&id(name)).unwrap();
                room("plain").latest_encryption_state().await.unwrap();
                let rooms = ["one", "plain", "two"].map(room);
                let answers = stage.devices.ask_about(&rooms, None).await;
                let mut said = BTreeMap::new();
                for (rooms, answer) in answers {
                    for room in rooms {
                        assert_eq!(said.insert(room, answer), None);
                    }
                }
                assert_eq!(said.remove(&id("plain")), Some(Devices::Known));
                // Whatever comes behind the fence says nothing.
                let told = if fence_goes_up { Devices::Fenced } else { told };
                assert_eq!(said, BTreeMap::from([(id("one"), told), (id("two"), told)]));

                stage.fence.send_replace(true);
                let from = stage.server.requests().len();
                let answers = stage.devices.ask_about(&rooms[..1], None).await;
                assert_eq!(answers, [(vec![id("one")], Devices::Fenced)]);
                assert_eq!(stage.asked(from).len(), 0, "behind the fence");
            }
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
            let fence: Arc<OnceLock<watch::Sender<bool>>> = Arc::default();
            let raised = fence.clone();
            let mut stage = Stage::new(
                json!({ "!r:localhost": room_of(true, &people) }),
                Box::new(move |request| {
                    if rest == Rest::Fence {
                        raised.get().unwrap().send_replace(true);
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
            let room = stage.client.get_room(&id("r")).unwrap();
            stage.devices.ask_about(&[room], None).await;
            assert_eq!(stage.asked(from).len(), 2, "{rest:?}");
            let known = stage.machine.get_user_devices(them.user, None).await;
            let known = known.unwrap().keys().count();
            assert_eq!(known, usize::from(rest != Rest::Fence), "{rest:?}");
        }
    }

    /// A room with `them` in it, at a server whose first answer about their devices is on its way until
    /// there is a permit, and says that they have this one. By the ones after that nobody has any.
    async fn with_a_slow_answer(way: &Arc<Semaphore>, them: &Side) -> Stage {
        let (way, asked) = (way.clone(), AtomicUsize::new(0));
        let told = them.published().to_string();
        let answer = move |_: &fake::Request| match asked.fetch_add(1, Ordering::SeqCst) {
            0 => fake::Reply::Held(way.clone(), told.clone()),
            _ => nobody_has_any(),
        };
        let rooms = json!({ "!r:localhost": room_of(true, &[them.user]) });
        Stage::new(rooms, Box::new(answer)).await
    }

    /// Another page has had the stores meanwhile, however short that was, and knows better by now. So an
    /// answer from before is not kept, and does not count: whoever wants to know has to ask again.
    #[tokio::test]
    async fn an_answer_about_devices_from_before_the_write_fence_is_not_kept() {
        for comes_down in [false, true] {
            let (way, them) = (Arc::new(Semaphore::new(0)), them().await);
            let stage = with_a_slow_answer(&way, &them).await;
            let from = stage.server.requests().len();
            let rooms = [stage.client.get_room(&id("r")).unwrap()];
            let known = async || {
                let known = stage.machine.get_user_devices(them.user, None).await;
                known.unwrap().keys().count()
            };
            let cut = async {
                stage
                    .until("the question", || !stage.asked(from).is_empty())
                    .await;
                stage.fence.send_replace(true);
                if comes_down {
                    stage.fence.send_replace(false);
                    way.add_permits(1);
                }
            };
            let began = Instant::now();
            let (answers, ()) = futures::join!(stage.devices.ask_about(&rooms, None), cut);
            // (Without the fence the answer would be waited for, which here does not come.)
            assert!(began.elapsed() < ANSWER / 2, "comes down: {comes_down}");
            assert_eq!(answers, [(vec![id("r")], Devices::Fenced)]);
            way.add_permits(1);
            // (Time enough to take it in.)
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(known().await, 0, "comes down: {comes_down}");
            stage.fence.send_replace(false);
            let answers = stage.devices.ask_about(&rooms, None).await;
            assert_eq!(answers, [(vec![id("r")], Devices::Known)]);
            assert_eq!(stage.asked(from).len(), 2);
        }
    }

    /// A message waits for the answer about devices when the write fence goes up, which does not come.
    /// Then it goes on like this for `behind` the fence. That is down again after that, and the question
    /// is asked again before the message goes.
    async fn is_asked_again_before_the_message(what: &str, behind: impl AsyncFnOnce()) {
        let (way, them) = (Arc::new(Semaphore::new(0)), them().await);
        let told = them.published().to_string();
        let is_next = Arc::new(AtomicBool::new(false));
        let (on_its_way, is_it) = (way.clone(), is_next.clone());
        let answer = move |request: &fake::Request| {
            if is_it.swap(false, Ordering::SeqCst) {
                fake::Reply::Held(on_its_way.clone(), told.clone())
            } else {
                fake::nobody_has_a_device(request)
            }
        };
        let rooms = json!({ "!r:localhost": room_of(true, &[them.user]) });
        let stage = Stage::new(rooms, Box::new(answer)).await;
        let room = stage.client.get_room(&id("r")).unwrap();
        // The SDK asks for whoever is new to it, and takes note of the answer. (Or it would ask again as it
        // sends.)
        stage
            .client
            .sync_once(SyncSettings::default())
            .await
            .unwrap();
        is_next.store(true, Ordering::SeqCst);
        let people = People {
            client: stage.client.clone(),
            devices: stage.devices.clone(),
            door: Default::default(),
        };
        let (events, _events) = matrix_event_channel();
        let manner = Manner::new(Duration::ZERO, &[]);
        let fence = stage.fence.subscribe();
        let mut keeper = Keeper::new(stage.client.clone(), fence, events, manner).await;
        let outbox = keeper.outbox();
        outbox.tell(Input::Began);
        outbox.tell(Input::Answered);
        keeper.begin(stage.client.clone(), people, || {
            stream::iter([true]).chain(stream::pending())
        });
        // (Or the first question is one of the outage before that.)
        let is_up = || !outbox.session().borrow().is_blind();
        stage.until("the sync", is_up).await;
        let from = stage.server.requests().len();
        let hello = RoomMessageEventContent::text_plain("hello");
        room.send_queue().send(hello.into()).await.unwrap();
        stage
            .until("the question", || !stage.asked(from).is_empty())
            .await;
        stage.fence.send_replace(true);
        behind().await;
        assert_eq!(stage.asked(from).len(), 1, "{what}: behind the fence");
        stage.fence.send_replace(false);
        let since = Instant::now();
        let goes_on = || stage.asked(from).len() >= 2 || stage.sent() > 0;
        stage.until("the next question", goes_on).await;
        let took = since.elapsed();
        assert!(took < ANSWER / 2, "{what}: {took:?}");
        stage.until("the message", || stage.sent() == 1).await;
        let requests = stage.server.requests();
        // (The SDK asks as it sends, but for nobody whom it knows of by then.)
        let asks = |request: &fake::Request| {
            request.path.ends_with("/keys/query") && request.body.contains(them.user.as_str())
        };
        let of_interest = requests[from..].iter().filter_map(|request| {
            let sends = request.path.contains("/send/").then_some("sends");
            sends.or_else(|| asks(request).then_some("asks"))
        });
        let order: Vec<_> = of_interest.collect();
        assert_eq!(order, ["asks", "asks", "sends"], "{what}");
        keeper.end().await;
    }

    /// What waits in a room does not go by a question that the write fence has cut short, and does not wait
    /// for the end of its time either: it is asked again as soon as the fence is down. Also if the fence
    /// is down before anybody else has noticed it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_question_that_the_write_fence_cuts_short_is_asked_again_before_the_message() {
        let runs = [0, 500, 5000].map(async |up_for| {
            let what = format!("up for {up_for}");
            is_asked_again_before_the_message(&what, async || {
                if up_for > 0 {
                    tokio::time::sleep(Duration::from_millis(up_for)).await;
                }
            })
            .await;
        });
        futures::future::join_all(runs).await;
    }

    /// In a frozen page whoever has asked does not even give up, and nobody hears of the fence before it is
    /// down again. The time of the question is long over by then, and that the server has not answered is
    /// none of its fault.
    #[tokio::test]
    async fn a_question_is_asked_again_after_the_page_was_frozen_for_longer_than_an_answer_takes() {
        // (The owner and whoever has asked are on this thread, too.)
        let freezes = async || std::thread::sleep(ANSWER + Duration::from_millis(500));
        is_asked_again_before_the_message("frozen", freezes).await;
    }

    /// One of the rooms has too many people for the same question, and what waits there goes without an
    /// answer. Not if the fence went up: then it is asked about both of them again.
    #[tokio::test]
    async fn a_room_that_is_left_out_as_the_write_fence_goes_up_is_asked_about_again_as_well() {
        for goes_up in [false, true] {
            let way = Arc::new(Semaphore::new(0));
            let on_its_way = way.clone();
            let answer = move |_: &fake::Request| {
                fake::Reply::Held(on_its_way.clone(), json!({ "device_keys": {} }).to_string())
            };
            let crowd = many(PEOPLE + 1);
            let crowd: Vec<&UserId> = crowd.iter().map(|person| &**person).collect();
            let rooms = json!({
                "!one:localhost": room_of(true, &[user_id!("@them:localhost")]),
                "!two:localhost": room_of(true, &crowd),
            });
            let stage = Stage::new(rooms, Box::new(answer)).await;
            let from = stage.server.requests().len();
            let rooms = ["one", "two"].map(|room| stage.client.get_room(&id(room)).unwrap());
            let answered = async {
                let asked = || !stage.asked(from).is_empty();
                stage.until("the question", asked).await;
                if goes_up {
                    stage.fence.send_replace(true);
                }
                way.add_permits(1);
            };
            let (answers, ()) = futures::join!(stage.devices.ask_about(&rooms, None), answered);
            let said: BTreeMap<_, _> = answers
                .iter()
                .flat_map(|(rooms, answer)| rooms.iter().map(move |room| (room.clone(), *answer)))
                .collect();
            let wanted = if goes_up {
                [Devices::Fenced, Devices::Fenced]
            } else {
                [Devices::Known, Devices::LeftOut]
            };
            let wanted = BTreeMap::from([(id("one"), wanted[0]), (id("two"), wanted[1])]);
            assert_eq!(said, wanted, "it goes up: {goes_up}");
        }
    }

    /// All rooms wait for one question at most, and what waits in them goes however it ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_waits_goes_however_the_question_about_devices_ends() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum End {
            Answered,
            Refused,
            Late,
            Cut,
            Panic,
        }
        const LATE: Duration = Duration::from_secs(1);
        let ends = [End::Answered, End::Refused, End::Late, End::Cut, End::Panic];
        let runs = ends.map(async |end| {
            let them = user_id!("@them:localhost");
            let questions = AtomicUsize::new(0);
            let stage = Stage::new(
                json!({
                    "!a:localhost": room_of(true, &[them]),
                    "!b:localhost": room_of(true, &[them]),
                }),
                Box::new(move |request| match end {
                    // (The SDK asks as well, right before it encrypts, and sends nothing without an
                    // answer.)
                    _ if questions.fetch_add(1, Ordering::SeqCst) > 0 => {
                        fake::nobody_has_a_device(request)
                    }
                    End::Answered | End::Panic => fake::nobody_has_a_device(request),
                    End::Refused => fake::Reply::Status(400, "{}".to_owned()),
                    End::Cut => fake::Reply::Cut,
                    End::Late => fake::Reply::Never,
                }),
            )
            .await;
            for room in ["a", "b"] {
                let queue = stage.client.get_room(&id(room)).unwrap().send_queue();
                let hello = RoomMessageEventContent::text_plain("hello");
                queue.send(hello.into()).await.unwrap();
            }
            let people = People {
                client: stage.client.clone(),
                devices: LateDevices {
                    answer: match end {
                        // (There is no such moment, which panics.)
                        End::Panic => Duration::MAX,
                        End::Late => LATE,
                        End::Answered | End::Refused | End::Cut => ANSWER,
                    },
                    ..stage.devices.clone()
                },
                door: Default::default(),
            };
            let from = stage.server.requests().len();
            let (events, _events) = matrix_event_channel();
            let before = Instant::now();
            let mut keeper = Keeper::at_work(people, &[], events).await;
            if end != End::Panic {
                let asked = || !stage.asked(from).is_empty();
                stage.until("the question", asked).await;
            }
            if end == End::Late {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let (sent, asked) = (stage.sent(), stage.asked(from));
                // (A machine that has too much to do may take longer for that than the question.)
                if before.elapsed() < LATE {
                    let count = (sent, asked.len());
                    assert_eq!(count, (0, 1), "one question for both rooms: {asked:?}");
                }
                stage.until("one message", || stage.sent() > 0).await;
                assert!(before.elapsed() >= LATE, "it went without the answer");
            }
            // (Nobody has a device, and no sync runs that would tell the SDK so for good. So it waits
            // 5 s for one before each of the two.)
            stage
                .until(&format!("both messages: {end:?}"), || stage.sent() == 2)
                .await;
            keeper.end().await;
        });
        futures::future::join_all(runs).await;
    }
}
