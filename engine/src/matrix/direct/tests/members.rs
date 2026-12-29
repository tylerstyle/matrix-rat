//! A list of members that is on its way as the write fence goes up is not written down any more: the
//! stores are another page's then, which takes from the list who gets the key of a message. Carol
//! is on that list here, and has left by the time it comes.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use matrix_sdk::ruma::UserId;
use matrix_sdk::{Client, Room, RoomMemberships};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use super::stage::{BOB, member_event, member_list, spawn_worker, stop};
use crate::matrix::direct::members::AT_ONCE;
use crate::matrix::direct::{Blocked, Door, Unsaid};
use crate::matrix::invite::tests as inviting;
use crate::matrix::manage::{ManageCmd, ManageEvent};
use crate::matrix::outbox;
use crate::matrix::rooms::tests::timeline_where;
use crate::matrix::spaces::fake::{self, ME, Reply, Request, Server};
use crate::matrix::verify::know_member;
use crate::matrix::verify::tests::wait_for;
use crate::matrix::{
    IdentityCmd, IdentityWatch, MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, test_folder,
};

const CAROL: &str = "@carol:localhost";
/// Nobody has heard of her: only the whole list says that she is not there.
const DORA: &str = "@dora:localhost";
const LIMIT: Duration = Duration::from_secs(20);

/// The members of `room`, for whoever asks: the first `refused` get none. The next list is an old
/// one, and on its way until there is a permit.
fn lists(
    room: &'static str,
    refused: usize,
    way: &Arc<Semaphore>,
) -> impl Fn(&Request) -> Option<Reply> + Send + Sync + use<> {
    let (way, asked) = (way.clone(), AtomicUsize::new(0));
    move |request| {
        if !asks_for(room, request) {
            return None;
        }
        let now = [(ME, "join"), (BOB, "join")];
        let before = asked.fetch_add(1, Ordering::SeqCst);
        Some(match before.cmp(&refused) {
            std::cmp::Ordering::Less => refusal(),
            std::cmp::Ordering::Equal => {
                let old = [now[0], now[1], (CAROL, "join")];
                Reply::Held(way.clone(), member_list(room, &old))
            }
            std::cmp::Ordering::Greater => Reply::Json(member_list(room, &now)),
        })
    }
}

fn refusal() -> Reply {
    let no = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
    Reply::Status(403, no.to_string())
}

fn asks_for(room: &str, request: &Request) -> bool {
    request.path.ends_with(&format!("/rooms/{room}/members"))
}

fn asked(server: &Server, room: &str) -> usize {
    inviting::count(server, |request| asks_for(room, request))
}

async fn is_asked(server: &Server, room: &str, times: usize, what: &str) {
    let is_asked = async {
        while asked(server, room) < times {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let is_asked = tokio::time::timeout(LIMIT, is_asked).await;
    assert!(is_asked.is_ok(), "{what}: nobody asked ({times})");
}

/// Alice in a room of which the store knows nobody else, and that it does not know them all.
struct Stage {
    server: Server,
    client: Client,
    room: Room,
    fence: watch::Sender<bool>,
    door: Door,
    way: Arc<Semaphore>,
}

impl Stage {
    async fn new() -> Self {
        let way = Arc::new(Semaphore::new(0));
        let state = vec![member_event(ME, "join")];
        let (server, client, room) =
            inviting::alice_in(state, None, lists(inviting::ROOM, 0, &way)).await;
        let fence = watch::Sender::new(false);
        let door = Door::behind(&fence);
        let stage = Self {
            server,
            client,
            room,
            fence,
            door,
            way,
        };
        stage.knows(&[ME], false).await;
        stage
    }

    /// Whom the SDK would give the key of the next message, and whether it takes them for all.
    async fn knows(&self, people: &[&str], all: bool) {
        let store = self.client.state_store();
        let stored = store.get_user_ids(self.room.room_id(), RoomMemberships::ACTIVE);
        let mut stored = stored.await.unwrap();
        stored.sort_unstable();
        assert_eq!(stored, people);
        assert_eq!(self.room.are_members_synced(), all);
    }

    /// What `loading` says when the fence goes up as the list is on its way, which comes right
    /// after.
    async fn cut_short<T>(&self, loading: impl Future<Output = T>) -> T {
        self.while_it_moves(&[true], loading).await
    }

    /// The same when the fence is down again before `loading` has gone on.
    async fn cut_short_in_between<T>(&self, loading: impl Future<Output = T>) -> T {
        self.while_it_moves(&[true, false], loading).await
    }

    async fn while_it_moves<T>(&self, fence: &[bool], loading: impl Future<Output = T>) -> T {
        let cut = async {
            is_asked(&self.server, inviting::ROOM, 1, "at first").await;
            for up in fence {
                self.fence.send_replace(*up);
            }
            self.way.add_permits(1);
        };
        let both = async { futures::join!(loading, cut).0 };
        let said = tokio::time::timeout(LIMIT, both).await;
        // (Time enough for the list to be taken in.)
        tokio::time::sleep(Duration::from_millis(200)).await;
        said.expect("it gives up")
    }
}

fn is_fenced(loaded: &Result<(), Unsaid>) -> bool {
    matches!(loaded, Err(Unsaid::Blocked(Blocked::Fenced)))
}

#[tokio::test]
async fn a_list_that_comes_when_the_write_fence_is_up_is_not_written_down() {
    let stage = Stage::new().await;
    let loaded = stage.cut_short(stage.door.load_members(&stage.room, LIMIT));
    assert!(is_fenced(&loaded.await));
    stage.knows(&[ME], false).await;
}

/// Another page has had the stores meanwhile, however short that was. Whoever needs the list asks for a
/// new one.
#[tokio::test]
async fn a_list_from_before_the_write_fence_is_not_written_down_after_it_either() {
    let stage = Stage::new().await;
    let loaded = stage.cut_short_in_between(stage.door.load_members(&stage.room, LIMIT));
    assert!(is_fenced(&loaded.await));
    stage.knows(&[ME], false).await;
    let stage = Stage::new().await;
    let looks = stage.door.see_to_the_members(&stage.room, 1, false, LIMIT);
    let looked = stage.cut_short_in_between(looks).await;
    assert_eq!(looked, Err(Blocked::Fenced));
    stage.knows(&[ME], false).await;

    let has_a_new_one = async |stage: &Stage, what: &str| {
        stage.knows(&[ME, BOB], true).await;
        assert_eq!(asked(&stage.server, inviting::ROOM), 2, "{what}");
    };
    let stage = Stage::new().await;
    let loading = stage.door.load_members_whenever(&stage.room, LIMIT);
    assert!(stage.cut_short_in_between(loading).await.is_ok());
    has_a_new_one(&stage, "a list that is missed").await;
    let stage = Stage::new().await;
    #[expect(clippy::disallowed_methods, reason = "what the SDK does by itself")]
    let loads = async || assert!(stage.room.sync_members().await.is_ok());
    let loading = stage.door.anew_after_the_fence(loads);
    stage.cut_short_in_between(loading).await;
    has_a_new_one(&stage, "a list that the SDK loads").await;
    let stage = Stage::new().await;
    let goes = stage.door.before_direct(&stage.room, LIMIT);
    assert_eq!(stage.cut_short_in_between(goes).await, Ok(()));
    has_a_new_one(&stage, "a message").await;
}

#[tokio::test]
async fn behind_the_write_fence_nobody_is_asked_and_a_whole_list_will_do() {
    let stage = Stage::new().await;
    stage.fence.send_replace(true);
    let loaded = stage.door.load_members(&stage.room, LIMIT).await;
    assert!(is_fenced(&loaded));
    assert_eq!(asked(&stage.server, inviting::ROOM), 0);
    stage.knows(&[ME], false).await;
    // And with the fence down it is loaded.
    stage.fence.send_replace(false);
    stage.way.add_permits(1);
    let loaded = stage.door.load_members(&stage.room, LIMIT).await;
    assert!(loaded.is_ok());
    stage.knows(&[ME, BOB, CAROL], true).await;
    stage.fence.send_replace(true);
    let whole = async {
        futures::join!(
            stage.door.load_members(&stage.room, LIMIT),
            stage.door.load_members_whenever(&stage.room, LIMIT),
        )
    };
    let whole = tokio::time::timeout(LIMIT, whole).await;
    assert!(matches!(whole, Ok((Ok(()), Ok(())))));
    assert_eq!(asked(&stage.server, inviting::ROOM), 1);
}

#[tokio::test]
async fn a_list_that_is_missed_is_asked_for_again_once_the_write_fence_is_down() {
    let stage = Stage::new().await;
    let mut loading = Box::pin(stage.door.load_members_whenever(&stage.room, LIMIT));
    let waits = tokio::time::timeout(Duration::from_millis(500), stage.cut_short(&mut loading));
    assert!(waits.await.is_err(), "it does not wait for the fence");
    stage.knows(&[ME], false).await;
    assert_eq!(asked(&stage.server, inviting::ROOM), 1);
    stage.fence.send_replace(false);
    let loaded = tokio::time::timeout(LIMIT, loading).await;
    assert!(loaded.expect("it goes on").is_ok());
    stage.knows(&[ME, BOB], true).await;
}

/// A server that does not answer holds nobody up for longer than they said.
#[tokio::test]
async fn a_list_that_does_not_come_in_time_is_given_up() {
    let stage = Stage::new().await;
    let limit = Duration::from_millis(100);
    let loaded = tokio::time::timeout(LIMIT, stage.door.load_members(&stage.room, limit)).await;
    assert!(matches!(loaded, Ok(Err(Unsaid::Late))));
}

/// Whoever is about to send something has the list loaded, and does not leave that to the SDK, which
/// does it as it encrypts the message and knows nothing of the fence.
#[tokio::test]
async fn the_list_that_a_message_needs_is_loaded_before_that_and_not_behind_the_write_fence() {
    let stage = Stage::new().await;
    let goes = stage.cut_short(stage.door.before_direct(&stage.room, LIMIT));
    assert_eq!(goes.await, Err(Blocked::Fenced));
    stage.knows(&[ME], false).await;
    assert_eq!(asked(&stage.server, inviting::ROOM), 1);
    stage.fence.send_replace(false);
    let goes = stage.door.before_direct(&stage.room, LIMIT);
    assert_eq!(goes.await, Ok(()));
    stage.knows(&[ME, BOB], true).await;
    assert_eq!(asked(&stage.server, inviting::ROOM), 2);
}

/// Not when the server does not answer, and not when it is asked for as many lists as may be on their
/// way at once.
#[tokio::test]
async fn a_message_does_not_wait_for_ever_for_the_list() {
    let stage = Stage::new().await;
    let goes = async || {
        let goes = stage
            .door
            .before_direct(&stage.room, Duration::from_millis(300));
        let goes = tokio::time::timeout(LIMIT, goes).await;
        assert_eq!(goes, Ok(Ok(())));
        asked(&stage.server, inviting::ROOM)
    };
    assert_eq!(goes().await, 1);
    let places = u32::try_from(AT_ONCE).unwrap();
    let others = stage.door.0.lists.acquire_many(places).await.unwrap();
    assert_eq!(goes().await, 1, "there is no place for it");
    stage.knows(&[ME], false).await;
    drop(others);
    assert_eq!(goes().await, 2);
    stage.knows(&[ME, BOB], true).await;
}

/// What was on its way does not take the place of what is asked for after the pause.
#[tokio::test]
async fn a_pause_ends_the_loading_of_the_lists_and_none_begins_in_it() {
    let mut stage = Stage::new().await;
    let session = outbox::ByHand::new(&stage.fence, Duration::ZERO);
    let (members, devices) = Default::default();
    stage.door = Door::new(session.outbox(), members, devices, Default::default());
    let lists = &stage.door.0.lists;
    let one_is_left = u32::try_from(AT_ONCE).unwrap() - 1;
    let _others = lists.acquire_many(one_is_left).await.unwrap();
    let looks = async || {
        let looks = stage.door.see_to_the_members(&stage.room, 1, false, LIMIT);
        let looks = tokio::time::timeout(LIMIT / 2, looks).await;
        looks.expect("it ends by itself")
    };
    let pauses = async {
        is_asked(&stage.server, inviting::ROOM, 1, "at first").await;
        session.pause();
        stage.way.add_permits(1);
    };
    let paused = Err(Blocked::Paused);
    let (one, other, ()) = futures::join!(looks(), looks(), pauses);
    assert_eq!((one, other), (paused, paused));
    assert_eq!(looks().await, paused);
    // Nor before it is known what the pause means for the members.
    session.goes_on_and_nobody_heard_yet();
    assert_eq!(looks().await, paused);
    tokio::time::sleep(Duration::from_millis(200)).await;
    stage.knows(&[ME], false).await;
    assert_eq!(asked(&stage.server, inviting::ROOM), 1);
    assert_eq!(lists.available_permits(), 1);
    // As it is known everybody is looked for by a new number.
    let number = || session.outbox().session().borrow().list_no();
    let before = number();
    session.resume();
    assert!(number() > before);
    assert_eq!(looks().await, Ok(()));
    stage.knows(&[ME, BOB], true).await;
}

#[tokio::test]
async fn a_room_whose_list_is_whole_does_not_stand_in_line() {
    let stage = Stage::new().await;
    stage.way.add_permits(1);
    let loaded = stage.door.load_members(&stage.room, LIMIT).await;
    assert!(loaded.is_ok());
    let places = u32::try_from(AT_ONCE).unwrap();
    let _others = stage.door.0.lists.acquire_many(places).await.unwrap();
    let looks = stage.door.see_to_the_members(&stage.room, 1, false, LIMIT);
    let looks = tokio::time::timeout(LIMIT / 2, looks).await;
    assert_eq!(looks, Ok(Ok(())));
}

/// Whoever writes in the new chat next asks once more who is in it.
#[tokio::test]
async fn who_is_in_a_new_chat_is_not_looked_up_behind_the_write_fence() {
    let stage = Stage::new().await;
    let bob = <&UserId>::try_from(BOB).unwrap();
    stage
        .cut_short(know_member(&stage.room, bob, &stage.door))
        .await;
    stage.knows(&[ME], false).await;
    assert_eq!(asked(&stage.server, inviting::ROOM), 1);
    // Nor does it wait to look once more, as it does where the list came without him.
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    know_member(&stage.room, bob, &stage.door).await;
    let took = began.elapsed();
    assert!(took < Duration::from_millis(100), "{took:?}");
    assert!(!stage.room.are_members_synced());
}

const ROOM: &str = "!room:localhost";
/// A chat that is made here.
const NEW: &str = "!new:localhost";

/// One of those who have the members of a room loaded in a session.
struct Loader {
    what: &'static str,
    /// What makes it do so (the check of the notifications does it by itself).
    command: Option<MatrixCmd>,
    room: &'static str,
    /// Whether the word came that says how it ended without the list.
    ends: Option<fn(&MatrixEvent) -> bool>,
}

fn loaders() -> Vec<Loader> {
    let profile = |room_id: Option<&str>| MatrixCmd::FetchUserProfile {
        request: 1,
        user_id: DORA.to_owned(),
        room_id: room_id.map(str::to_owned),
    };
    let has_profile = |event: &MatrixEvent| matches!(event, MatrixEvent::UserProfile { .. });
    vec![
        Loader {
            what: "the check of the notifications",
            command: None,
            room: ROOM,
            ends: None,
        },
        Loader {
            what: "the names to complete",
            command: Some(MatrixCmd::FetchMembers {
                room_id: ROOM.to_owned(),
            }),
            room: ROOM,
            ends: None,
        },
        Loader {
            what: "the names in the timeline",
            command: Some(MatrixCmd::OpenRoom {
                room_id: ROOM.to_owned(),
                generation: 1,
            }),
            room: ROOM,
            ends: None,
        },
        Loader {
            what: "a message that waits",
            command: Some(MatrixCmd::Send {
                send: 1,
                room_id: ROOM.to_owned(),
                message: crate::format::parse("hello"),
                reply_to: None,
            }),
            room: ROOM,
            ends: None,
        },
        Loader {
            what: "the identities in the room",
            command: Some(MatrixCmd::Identity(IdentityCmd::Watch(Some(
                IdentityWatch {
                    id: 1,
                    room_id: ROOM.to_owned(),
                },
            )))),
            room: ROOM,
            ends: None,
        },
        Loader {
            what: "somebody in the room",
            command: Some(profile(Some(ROOM))),
            room: ROOM,
            ends: Some(has_profile),
        },
        Loader {
            what: "the rooms shared with somebody",
            command: Some(profile(None)),
            room: ROOM,
            ends: Some(has_profile),
        },
        Loader {
            what: "marking a direct chat",
            command: Some(MatrixCmd::Manage(ManageCmd::SetDirect {
                room_id: ROOM.to_owned(),
                direct: true,
            })),
            room: ROOM,
            ends: Some(|event| {
                let MatrixEvent::Manage(ManageEvent::Done { result, .. }) = event else {
                    return false;
                };
                let why = "Could not update the direct-chat setting: another tab is in use";
                assert_eq!(*result, Err(why.to_owned()));
                true
            }),
        },
        Loader {
            what: "a new direct chat",
            command: Some(MatrixCmd::Manage(ManageCmd::DirectChat {
                request: 1,
                user_id: BOB.to_owned(),
                create: true,
            })),
            room: NEW,
            ends: Some(|event| {
                let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) = event else {
                    return false;
                };
                assert_eq!(*result, Ok(NEW.to_owned()));
                true
            }),
        },
    ]
}

/// The room as the sync tells of it: Bob has written there. It says nothing of who is in it, not even
/// that Alice is.
fn told_by_the_sync() -> Value {
    let state = [
        fake::state("m.room.create", "", json!({ "room_version": "10" })),
        fake::state("m.room.name", "", json!({ "name": "Room" })),
        inviting::encryption(),
    ];
    let message = json!({
        "type": "m.room.message",
        "event_id": "$hello:localhost",
        "sender": BOB,
        "origin_server_ts": 100,
        "content": { "msgtype": "m.text", "body": "hello" },
    });
    json!({
        ROOM: {
            "initial": true,
            "name": "Room",
            "joined_count": 3,
            "invited_count": 0,
            "timeline": [message],
            "required_state": state,
        },
    })
}

/// All that load the list in a session are behind the fence of its page. And whoever misses it as
/// long as it is not there asks again after the fence, without being told to.
#[tokio::test(flavor = "multi_thread")]
async fn no_list_of_members_is_written_down_in_a_session_whose_page_has_the_write_fence_up() {
    let tries = loaders().into_iter().map(|loader| {
        let what = loader.what;
        let stays_out = tokio::time::timeout(Duration::from_secs(90), stays_out(loader));
        let task = tokio::spawn(stays_out);
        async move { (!matches!(task.await, Ok(Ok(())))).then_some(what) }
    });
    let failed: Vec<&str> = futures::future::join_all(tries)
        .await
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(failed, [""; 0], "(each says why above)");
}

/// A session with [`ROOM`], in which nobody says how somebody stands to a room but `lists`.
fn told_by(
    lists: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
) -> impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static {
    let sync = fake::syncing(|at| (at == 0).then(told_by_the_sync));
    move |request| {
        if request.path.ends_with("/createRoom") {
            return Some(Reply::Json(json!({ "room_id": NEW }).to_string()));
        }
        if request.method == "GET" && request.path.contains("/state/m.room.member/") {
            return Some(refusal());
        }
        lists(request).or_else(|| sync(request))
    }
}

/// The page puts up the fence while `loader` waits for the list.
async fn stays_out(loader: Loader) {
    let Loader {
        what,
        command,
        room,
        ends,
    } = loader;
    let way = Arc::new(Semaphore::new(0));
    // The check of the notifications begins by itself, as the sync does not say that Alice is in the
    // room, and asks once. The others are looked at without it.
    let refused = usize::from(command.is_some() && room == ROOM);
    let mut session = Session::begin(what, told_by(lists(room, refused, &way))).await;
    if let Some(command) = command {
        session.is_checked().await;
        session.worker.send(command);
    }
    is_asked(&session.server, room, refused + 1, what).await;
    session.worker.arm_write_fence();
    way.add_permits(1);
    match ends {
        Some(ends) => wait_for(&mut session.events, what, ends).await,
        None => tokio::time::sleep(Duration::from_millis(500)).await,
    }
    let behind = asked(&session.server, room);
    assert_eq!(behind, refused + 1, "{what}: asked behind the fence");
    session.fence_comes_down();
    if ends.is_none() {
        is_asked(&session.server, room, refused + 2, what).await;
    }
    // What the store has now is told, and where it has nothing the server is asked.
    session.worker.send(MatrixCmd::FetchMembers {
        room_id: room.to_owned(),
    });
    wait_for(&mut session.events, what, |event| {
        let MatrixEvent::RoomMembers { members, .. } = event else {
            return false;
        };
        let mut there: Vec<&str> = members.iter().map(|it| it.user_id.as_str()).collect();
        there.sort_unstable();
        assert_eq!(there, [ME, BOB], "{what}: an old list");
        true
    })
    .await;
    assert_eq!(asked(&session.server, room), refused + 2, "{what}");
    session.end().await;
}

/// The real worker, signed in, with the rooms there.
struct Session {
    server: Server,
    worker: MatrixHandle,
    events: MatrixEventRx,
    root: PathBuf,
}

impl Session {
    async fn begin(
        what: &str,
        answer: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
    ) -> Self {
        let server = Server::answering(json!({}), Box::new(answer)).await;
        let root = test_folder(&what.replace(' ', "-"));
        let (worker, mut events) = spawn_worker(&root);
        worker.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        wait_for(&mut events, "the first sync", |event| {
            matches!(event, MatrixEvent::CaughtUp)
        })
        .await;
        Self {
            server,
            worker,
            events,
            root,
        }
    }

    /// The check of the notifications has asked for the members of [`ROOM`] in vain. It does so once.
    async fn is_checked(&self) {
        is_asked(&self.server, ROOM, 1, "the check of the notifications").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(asked(&self.server, ROOM), 1, "somebody else asks");
    }

    /// The user opens Bob's profile, which names the rooms they share.
    fn looks_for_bob(&self, request: u64) {
        self.worker.send(MatrixCmd::FetchUserProfile {
            request,
            user_id: BOB.to_owned(),
            room_id: None,
        });
    }

    /// The rooms that this look found, and whether some may be missing.
    async fn shared_with_bob(&mut self, look: u64) -> (Vec<String>, bool) {
        let mut found = None;
        wait_for(&mut self.events, "Bob's profile", |event| {
            if let MatrixEvent::UserProfile {
                request,
                result: Ok(profile),
            } = event
                && *request == look
            {
                let rooms = profile.shared_rooms.iter();
                let rooms = rooms.map(|room| room.room_id.clone()).collect();
                found = Some((rooms, profile.shared_rooms_incomplete));
            }
            found.is_some()
        })
        .await;
        found.unwrap()
    }

    /// As the page does it when it has its place again.
    fn fence_comes_down(&self) {
        self.worker.disarm_write_fence();
        self.worker.send(MatrixCmd::ResumeSync);
    }

    async fn end(self) {
        stop(self.worker, self.events).await;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A room whose list does not come is left out of the looks for shared rooms for a while. That the
/// page had to give its place away for a moment is no reason for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_room_that_was_given_up_at_the_write_fence_is_asked_for_at_the_next_look() {
    let way = Arc::new(Semaphore::new(0));
    let answer = told_by(lists(ROOM, 1, &way));
    let mut session = Session::begin("the next look", answer).await;
    session.is_checked().await;
    session.looks_for_bob(1);
    is_asked(&session.server, ROOM, 2, "the first look").await;
    session.worker.arm_write_fence();
    let shared = session.shared_with_bob(1).await;
    assert_eq!(
        shared,
        (vec![], true),
        "(the rooms, and whether some are missing)"
    );
    session.fence_comes_down();
    session.looks_for_bob(2);
    let shared = session.shared_with_bob(2).await;
    assert_eq!(shared, (vec![ROOM.to_owned()], false));
    assert_eq!(asked(&session.server, ROOM), 3);
    session.end().await;
}

/// The senders wait for their names while the list is loaded, and would do so for good.
#[tokio::test(flavor = "multi_thread")]
async fn the_senders_have_their_names_once_the_write_fence_is_down() {
    let way = Arc::new(Semaphore::new(0));
    let lists = lists(ROOM, 1, &way);
    let sync = fake::syncing(|at| (at == 0).then(told_by_the_sync));
    let named = move |request: &Request| {
        let list = match lists(request)? {
            Reply::Json(list) => list,
            other => return Some(other),
        };
        let mut list: Value = serde_json::from_str(&list).ok()?;
        for event in list["chunk"].as_array_mut()? {
            if event["state_key"] == json!(BOB) {
                event["content"]["displayname"] = json!("Bobby");
            }
        }
        Some(Reply::Json(list.to_string()))
    };
    let answer = move |request: &Request| named(request).or_else(|| sync(request));
    let mut session = Session::begin("names after the fence", answer).await;
    session.is_checked().await;
    session.worker.send(MatrixCmd::OpenRoom {
        room_id: ROOM.to_owned(),
        generation: 1,
    });
    is_asked(&session.server, ROOM, 2, "the timeline").await;
    session.worker.arm_write_fence();
    tokio::time::sleep(Duration::from_millis(200)).await;
    session.fence_comes_down();
    timeline_where(&mut session.events, ROOM, 1, |messages| {
        messages.iter().any(|message| message.sender == "Bobby")
    })
    .await;
    session.end().await;
}
