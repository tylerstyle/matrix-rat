//! Who somebody is, asked right before the write fence goes up: the answer is not written down any
//! more. Here it is an old one each time, from before they had a new identity on a new device.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::ruma::{UserId, user_id};
use matrix_sdk::{Client, Room};
use serde_json::json;
use tokio::sync::{Semaphore, watch};

use crate::matrix::crypto_handle::tests::them_on;
use crate::matrix::devices::Keyless;
use crate::matrix::direct::{Blocked, Door, Unsaid};
use crate::matrix::invite::tests as inviting;
use crate::matrix::invite::{self, Doubt};
use crate::matrix::spaces::fake::{ME, Reply, Request, Server, client_with_databases};
use crate::matrix::{
    DevicesCmd, MatrixEventRx, UserVerifyStatus, devices, matrix_event_channel, people, verify,
};
use crate::upload::tests::Scratch;

const LIMIT: Duration = Duration::from_secs(20);
/// Long before the sessions are looked at by the clock.
const SOON: Duration = Duration::from_secs(10);

fn them() -> &'static UserId {
    user_id!("@them:localhost")
}

fn asks_for(user: &UserId, request: &Request) -> bool {
    request.path.ends_with("/keys/query") && request.body.contains(user.as_str())
}

/// Alice, and a server that knows somebody else.
struct Stage {
    server: Server,
    client: Client,
    room: Room,
    fence: watch::Sender<bool>,
    door: Door,
    way: Arc<Semaphore>,
}

impl Stage {
    /// Nothing is known of them here. The first answer about them is an old one, and on its way until
    /// there is a permit.
    async fn new() -> Self {
        Self::after(&[]).await
    }

    /// The same once they were asked for, and had the device `FIRST` then.
    async fn who_met_them() -> Self {
        let stage = Self::after(&["FIRST"]).await;
        let met = stage.door.ask_for_identity(&stage.client, them(), LIMIT);
        assert!(matches!(met.await, Ok(Some(_))));
        stage.knows(&["FIRST"]).await;
        stage
    }

    async fn after(before: &[&str]) -> Self {
        let mut answers = Vec::new();
        for device in before.iter().chain(&["OLD", "NEW"]) {
            answers.push(them_on(device).await.published().to_string());
        }
        let (held, asked) = (before.len(), AtomicUsize::new(0));
        let way = Arc::new(Semaphore::new(0));
        let on_its_way = way.clone();
        let (server, client, room) = inviting::alice_in(vec![], None, move |request| {
            if !asks_for(them(), request) {
                return None;
            }
            let now = asked.fetch_add(1, Ordering::SeqCst);
            let answer = answers.get(now).or(answers.last())?.clone();
            Some(if now == held {
                Reply::Held(on_its_way.clone(), answer)
            } else {
                Reply::Json(answer)
            })
        })
        .await;
        let fence = watch::Sender::new(false);
        let door = Door::behind(&fence);
        Self {
            server,
            client,
            room,
            fence,
            door,
            way,
        }
    }

    /// The devices of theirs in the store, which has an identity of theirs along with them.
    async fn knows(&self, wanted: &[&str]) {
        let keys = self.client.encryption();
        let devices = keys.get_user_devices(them()).await.unwrap();
        let devices: Vec<_> = devices
            .devices()
            .map(|one| one.device_id().to_string())
            .collect();
        assert_eq!(devices, wanted);
        let identity = keys.get_user_identity(them()).await.unwrap();
        assert_eq!(identity.is_some(), !wanted.is_empty());
    }

    fn asked(&self, user: &UserId) -> usize {
        inviting::count(&self.server, |request| asks_for(user, request))
    }

    async fn is_asked(&self, user: &UserId, times: usize) {
        let is_asked = async {
            while self.asked(user) < times {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let is_asked = tokio::time::timeout(LIMIT, is_asked).await;
        assert!(is_asked.is_ok(), "nobody asked ({times})");
    }

    /// What `asking` says when the fence goes up as the answer is on its way, which comes right
    /// after. It is the answer number `number` about `user`.
    async fn cut_short<T>(
        &self,
        (user, number): (&UserId, usize),
        asking: impl Future<Output = T>,
    ) -> T {
        self.while_it_moves((user, number), &[true], asking).await
    }

    async fn while_it_moves<T>(
        &self,
        (user, number): (&UserId, usize),
        fence: &[bool],
        asking: impl Future<Output = T>,
    ) -> T {
        let cut = async {
            self.is_asked(user, number).await;
            for up in fence {
                self.fence.send_replace(*up);
            }
            self.way.add_permits(1);
        };
        let both = async { futures::join!(asking, cut).0 };
        let said = tokio::time::timeout(LIMIT, both).await;
        // (Time enough for the answer to be taken in.)
        tokio::time::sleep(Duration::from_millis(200)).await;
        said.expect("it gives up")
    }
}

fn is_fenced(asked: &Result<Option<UserIdentity>, Unsaid>) -> bool {
    matches!(asked, Err(Unsaid::Blocked(Blocked::Fenced)))
}

#[tokio::test]
async fn who_somebody_was_is_not_written_down_when_the_answer_comes_behind_the_write_fence() {
    let stage = Stage::new().await;
    let asking = stage.door.ask_for_identity(&stage.client, them(), LIMIT);
    assert!(is_fenced(&stage.cut_short((them(), 1), asking).await));
    stage.knows(&[]).await;

    let stage = Stage::who_met_them().await;
    let asking = stage.door.ask_for_identity(&stage.client, them(), LIMIT);
    assert!(is_fenced(&stage.cut_short((them(), 2), asking).await));
    stage.knows(&["FIRST"]).await;
}

/// Then nothing but the fence keeps the old answer out (`matrix::fence`). Whoever misses it asks for a
/// new one.
#[tokio::test]
async fn an_answer_from_before_the_write_fence_is_not_written_down_after_it_either() {
    let in_between = [true, false];
    let stage = Stage::new().await;
    let asking = stage.door.ask_for_identity(&stage.client, them(), LIMIT);
    let asked = stage.while_it_moves((them(), 1), &in_between, asking).await;
    assert!(is_fenced(&asked));
    stage.knows(&[]).await;

    let stage = Stage::new().await;
    let asking = stage
        .door
        .ask_for_identity_whenever(&stage.client, them(), LIMIT);
    let asked = stage.while_it_moves((them(), 1), &in_between, asking).await;
    assert!(matches!(asked, Ok(Some(_))));
    stage.knows(&["NEW"]).await;
    assert_eq!(stage.asked(them()), 2);
}

#[tokio::test]
async fn behind_the_write_fence_nobody_is_asked_who_somebody_is() {
    let stage = Stage::who_met_them().await;
    stage.fence.send_replace(true);
    let asked = stage
        .door
        .ask_for_identity(&stage.client, them(), LIMIT)
        .await;
    assert!(is_fenced(&asked));
    let asking = stage
        .door
        .ask_for_identity_whenever(&stage.client, them(), LIMIT);
    let mut asking = Box::pin(asking);
    let waits = tokio::time::timeout(Duration::from_millis(200), &mut asking).await;
    assert!(waits.is_err(), "it does not wait for the fence");
    assert_eq!(stage.asked(them()), 1);
    // And with the fence down they are asked for.
    stage.fence.send_replace(false);
    stage.way.add_permits(1);
    let asked = tokio::time::timeout(LIMIT, asking).await;
    assert!(matches!(asked, Ok(Ok(Some(_)))));
    stage.knows(&["OLD"]).await;
    assert_eq!(stage.asked(them()), 2);
}

/// A server that does not answer holds nobody up for longer than they said.
#[tokio::test]
async fn an_answer_about_somebody_that_does_not_come_in_time_is_given_up() {
    let stage = Stage::new().await;
    let limit = Duration::from_millis(100);
    let asking = stage
        .door
        .ask_for_identity_whenever(&stage.client, them(), limit);
    let asked = tokio::time::timeout(LIMIT, asking).await;
    assert!(matches!(asked, Ok(Err(Unsaid::Late))));
}

/// That their keys could not be asked for is not that they have none.
#[tokio::test]
async fn a_look_at_somebody_that_the_write_fence_cuts_short_says_that_it_is_not_known() {
    let stage = Stage::new().await;
    let look = || people::lookup_verify_status(&stage.client, &stage.door, them());
    let seen = stage.cut_short((them(), 1), look()).await;
    assert_eq!(seen, (UserVerifyStatus::Unknown, None));
    stage.fence.send_replace(false);
    let (status, identity) = look().await;
    assert_eq!(status, UserVerifyStatus::Unverified);
    assert!(identity.is_some());
    stage.knows(&["NEW"]).await;
}

#[tokio::test]
async fn nor_is_it_known_where_the_server_does_not_say_which_keys_somebody_has() {
    let (_server, client, _room) = inviting::alice_in(vec![], None, move |request| {
        let forbidden = json!({ "errcode": "M_FORBIDDEN", "error": "no" }).to_string();
        asks_for(them(), request).then_some(Reply::Status(403, forbidden))
    })
    .await;
    let seen = people::lookup_verify_status(&client, &Door::default(), them()).await;
    assert_eq!(seen, (UserVerifyStatus::Unknown, None));
}

#[tokio::test]
async fn whoever_is_invited_as_the_write_fence_goes_up_counts_as_unchecked() {
    let stage = Stage::who_met_them().await;
    let look = || invite::doubt(&stage.room, &stage.door, them().as_str());
    let doubt = stage.cut_short((them(), 2), look()).await;
    assert_eq!(doubt, Some(Doubt::Unchecked));
    stage.knows(&["FIRST"]).await;
    stage.fence.send_replace(false);
    assert!(matches!(look().await, Some(Doubt::Changed(_))));
}

#[tokio::test]
async fn a_verification_that_the_write_fence_stops_says_that_another_tab_is_in_use() {
    let stage = Stage::new().await;
    let asking = verify::identity_of(&stage.client, &stage.door, them());
    let said = stage.cut_short((them(), 1), asking).await;
    let why = "Could not send the verification request: another tab is in use";
    assert_eq!(said.err().as_deref(), Some(why));
}

/// Alice has another session, without keys, and a server that says so when there is a permit.
async fn with_a_session_without_keys() -> Stage {
    with_a_session_without_keys_in(None).await
}

/// The same with what she keeps in databases in that folder, which are waited for.
async fn with_a_session_without_keys_in(stores: Option<&Path>) -> Stage {
    let me = <&UserId>::try_from(ME).unwrap();
    let (way, begun) = (
        Arc::new(Semaphore::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let (on_its_way, has_begun) = (way.clone(), begun.clone());
    let (server, client, room) = inviting::alice_in(vec![], None, move |request| {
        if request.path.ends_with("/devices") {
            let devices = json!([{ "device_id": "FAKE" }, { "device_id": "KEYLESS" }]);
            return Some(Reply::Json(json!({ "devices": devices }).to_string()));
        }
        let held = asks_for(me, request) && has_begun.load(Ordering::SeqCst);
        let nobody = json!({ "device_keys": {} }).to_string();
        held.then(|| Reply::Held(on_its_way.clone(), nobody))
    })
    .await;
    let (client, room) = match stores {
        Some(stores) => {
            let client = client_with_databases(&server, stores).await;
            let room = client.get_room(room.room_id()).unwrap();
            (client, room)
        }
        None => (client, room),
    };
    // (The SDK asks for its own account as it starts.)
    client
        .encryption()
        .wait_for_e2ee_initialization_tasks()
        .await;
    begun.store(true, Ordering::SeqCst);
    let fence = watch::Sender::new(false);
    let door = Door::behind(&fence);
    Stage {
        server,
        client,
        room,
        fence,
        door,
        way,
    }
}

/// A session without keys is asked about once, and not again with each look. A question that was cut
/// short was none.
#[tokio::test]
async fn a_session_whose_keys_the_write_fence_kept_away_is_asked_about_at_the_next_look() {
    let me = <&UserId>::try_from(ME).unwrap();
    let stage = with_a_session_without_keys().await;
    let (before, mut keyless) = (stage.asked(me), Keyless::default());
    let look = devices::list(&stage.client, &stage.door, &mut keyless, LIMIT);
    let list = stage.cut_short((me, before + 1), look).await;
    assert_eq!(
        list.unwrap().sessions.len(),
        2,
        "the list is there all the same"
    );
    stage.fence.send_replace(false);
    stage.way.add_permits(10);
    for looks in ["at the next look", "no more after that"] {
        let list = devices::list(&stage.client, &stage.door, &mut keyless, LIMIT).await;
        assert_eq!(list.unwrap().sessions.len(), 2);
        assert_eq!(stage.asked(me), before + 2, "{looks}");
    }
}

/// That nobody answers for the keys of one session does not take the whole list away.
#[tokio::test]
async fn the_sessions_are_there_in_time_also_if_nobody_answers_for_the_keys_of_one() {
    let stage = with_a_session_without_keys().await;
    let (budget, mut keyless) = (Duration::from_secs(2), Keyless::default());
    let look = devices::list(&stage.client, &stage.door, &mut keyless, budget);
    let list = tokio::time::timeout(budget, look).await;
    let list = list.expect("not in the time that they are waited for");
    assert_eq!(list.unwrap().sessions.len(), 2);
    assert_eq!(keyless.asked.len(), 1, "it is not asked about again");
}

/// Somebody looks at the sessions, and hears of nothing new about them. The write fence is up.
async fn whoever_looks(stage: &Stage) -> (devices::Devices, MatrixEventRx) {
    stage.fence.send_replace(true);
    let (events, told) = matrix_event_channel();
    let mut devices = devices::Devices::new(stage.client.clone(), events);
    devices = devices.with_door(stage.door.clone());
    devices.handle(DevicesCmd::Watch(Some(1)));
    let looks = || inviting::count(&stage.server, |request| request.path.ends_with("/devices"));
    let is_quiet = async {
        // (It looks a few times as it begins, as what it listens to is told for the first time.)
        let mut seen = 0;
        while seen == 0 || seen != looks() {
            seen = looks();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::time::timeout(LIMIT, is_quiet).await.unwrap();
    (devices, told)
}

/// And not half a minute later.
#[tokio::test]
async fn the_sessions_are_looked_at_again_as_soon_as_the_write_fence_is_down() {
    let stage = with_a_session_without_keys().await;
    stage.way.add_permits(1);
    let me = <&UserId>::try_from(ME).unwrap();
    let before = stage.asked(me);
    let _looks = whoever_looks(&stage).await;
    assert_eq!(stage.asked(me), before, "behind the fence");
    stage.fence.send_replace(false);
    let asked = tokio::time::timeout(SOON, stage.is_asked(me, before + 1));
    assert!(asked.await.is_ok(), "it waits for the clock");
}

/// The page was frozen, and the fence is down again before the look at the sessions has ended.
#[tokio::test]
async fn nor_does_a_question_wait_for_the_clock_that_a_short_write_fence_cut_short() {
    let scratch = Scratch::new("short-fence");
    let stage = with_a_session_without_keys_in(Some(&scratch.0.join("stores"))).await;
    let me = <&UserId>::try_from(ME).unwrap();
    let before = stage.asked(me);
    let _looks = whoever_looks(&stage).await;
    stage.fence.send_replace(false);
    stage.is_asked(me, before + 1).await;
    stage.fence.send_replace(true);
    // Whoever looks hears of it now, and then waits for the databases.
    tokio::task::yield_now().await;
    stage.fence.send_replace(false);
    let asked = tokio::time::timeout(SOON, stage.is_asked(me, before + 2));
    assert!(asked.await.is_ok(), "it waits for the clock");
}
