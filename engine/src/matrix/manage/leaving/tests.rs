use std::collections::BTreeSet;
use std::time::Duration;

use matrix_sdk::RoomState;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use serde_json::{Value, json};

use super::back_from;
use crate::matrix::direct::Door;
use crate::matrix::left::LeftRooms;
use crate::matrix::manage::tests::{commands, next_manage, told, unanswered};
use crate::matrix::manage::{ManageCmd, ManageEvent, head};
use crate::matrix::spaces::fake::{self, Reply};
use crate::replaced::{CHAIN_MAX, Lineage, superseded};
use crate::way_out::WayOut;

mod server;

const R0: &str = "!r0:localhost";
const R1: &str = "!r1:localhost";
const R2: &str = "!r2:localhost";
const R3: &str = "!r3:localhost";

/// Says to the child process which of its cases it is to go through.
const CHILD: &str = "MATRIX_RAT_TEST_LEAVING_CHILD";

/// `room` of a sync, which says that it came after the room `before`.
fn after(before: &str, mut room: Value) -> Value {
    let parts = room.as_object_mut().unwrap().values_mut();
    let mut created = parts.filter_map(|part| part["events"].get_mut(0));
    let created = created.find(|event| event["type"] == "m.room.create");
    created.unwrap()["content"]["predecessor"] = json!({ "room_id": before, "event_id": "$last" });
    room
}

/// What a room says that goes on in the room `next`.
fn goes_on_in(next: &str) -> Value {
    let content = json!({ "body": "", "replacement_room": next });
    fake::state("m.room.tombstone", "", content)
}

/// A room we are in that goes on in `next`.
fn replaced_by(next: &str) -> Value {
    fake::joined(false, vec![goes_on_in(next)])
}

/// What there was to see after rooms were left.
#[derive(Debug)]
struct After {
    told: Vec<Result<(), String>>,
    /// What each of them was: left, or an invitation declined.
    ways: Vec<WayOut>,
    /// Whether the window on each said before that older versions of it go along.
    warned: Vec<bool>,
    /// The rooms that the server was asked to let us out of, in that order, and those that it was
    /// asked to forget.
    left: Vec<String>,
    forgotten: BTreeSet<String>,
    /// Those that we are in, or invited to, or that we asked to join.
    stay: BTreeSet<String>,
    /// Those that this session knows as left.
    gone: BTreeSet<String>,
}

fn set<const N: usize>(rooms: [&str; N]) -> BTreeSet<String> {
    rooms.map(str::to_owned).into()
}

/// Has the worker leave each of `leave` at once, on a server with these `rooms`, where `answer`
/// says what comes of leaving a room if it is not as usual.
async fn leaves(
    rooms: &Value,
    leave: &[&str],
    answer: impl Fn(&str) -> Option<Reply> + Send + Sync + 'static,
) -> After {
    let ids = rooms.as_object().unwrap().values();
    let ids = ids.flat_map(|rooms| rooms.as_object().unwrap().keys());
    let ids: Vec<String> = ids.cloned().collect();
    let to_leave = |request: &fake::Request| {
        let path = request.path.strip_suffix("/leave")?;
        path.rsplit('/').next().map(str::to_owned)
    };
    let answer = move |request: &fake::Request| answer(&to_leave(request)?);
    let server = fake::Server::answering(rooms.clone(), Box::new(answer)).await;
    let (client, inside) = fake::own_client(&server, Some(Duration::from_secs(1))).await;
    let known = LeftRooms::default();
    let (manager, mut events) = commands(&client, &known).await;
    let mut manager = manager.with_crypto(inside);
    let settings = client.notification_settings().await;
    let mut warned = Vec::new();
    for room in leave {
        let room = client.get_room(<&RoomId>::try_from(*room).unwrap());
        let details = head(&room.unwrap(), &Door::default(), &settings, None, None, &[]).await;
        warned.push(details.older_rooms);
    }
    for room in leave {
        let room_id = (*room).to_owned();
        manager.handle(ManageCmd::Leave { room_id });
    }
    let (mut told, mut ways) = (Vec::new(), Vec::new());
    while told.len() < leave.len() {
        if let ManageEvent::Left { result, way, .. } = next_manage(&mut events).await {
            told.push(result);
            ways.push(way);
        }
    }
    manager.stop();
    let asked = |what: &str| -> Vec<String> {
        let requests = server.requests().into_iter();
        let paths = requests.filter_map(|r| r.path.strip_suffix(what).map(str::to_owned));
        let rooms = paths.filter_map(|path| path.rsplit('/').next().map(str::to_owned));
        rooms.collect()
    };
    let ids_that = |are: &dyn Fn(&RoomId) -> bool| -> BTreeSet<String> {
        let ids = ids.iter().filter(|id| are(id.as_str().try_into().unwrap()));
        ids.cloned().collect()
    };
    After {
        told,
        ways,
        warned,
        left: asked("/leave"),
        forgotten: asked("/forget").into_iter().collect(),
        stay: ids_that(&|id| {
            let room = client.get_room(id);
            room.is_some_and(|room| !matches!(room.state(), RoomState::Left | RoomState::Banned))
        }),
        gone: ids_that(&|id| known.is_left(id)),
    }
}

fn as_usual(_room: &str) -> Option<Reply> {
    None
}

/// Whatever the invitation says came before the room, and whatever that room says.
#[tokio::test]
async fn declining_an_invitation_or_taking_a_request_back_is_about_that_room_alone() {
    for (was, room, expected) in [
        ("invite", fake::invited(false), WayOut::Decline),
        ("knock", fake::knocked(false), WayOut::Withdraw),
    ] {
        for before in [fake::joined(false, vec![]), replaced_by(R1)] {
            let rooms = json!({ was: { R1: after(R0, room.clone()) }, "join": { R0: before } });
            let seen = leaves(&rooms, &[R1], as_usual).await;
            assert_eq!(seen.told, [Ok(())], "{was}");
            assert_eq!(seen.ways, [expected], "{was}");
            assert_eq!(seen.warned, [false], "{was}");
            assert_eq!(seen.left, [R1], "{was}");
            assert_eq!(seen.forgotten, set([R1]), "{was}");
            assert_eq!(seen.stay, set([R0]), "{was}");
            assert_eq!(seen.gone, set([R1]), "{was}");
        }
    }
}

/// The server refuses it, or does not answer: until the app gives up asking, or for as long as
/// the browser would wait.
#[tokio::test]
async fn what_did_not_work_is_told_in_the_words_of_what_was_asked_for() {
    let leaves_it = |request: &fake::Request| request.path.ends_with("/leave");
    for (was, room, refused, unsure) in [
        (
            "join",
            fake::joined(false, vec![]),
            "Could not leave: ",
            "It is not known whether you left the room: ",
        ),
        (
            "invite",
            fake::invited(false),
            "Could not decline the invitation: ",
            "It is not known whether you declined the invitation: ",
        ),
        (
            "knock",
            fake::knocked(false),
            "Could not withdraw the join request: ",
            "It is not known whether you withdrew the join request: ",
        ),
    ] {
        let rooms = json!({ was: { R1: room } });
        let no = json!({ "errcode": "M_UNKNOWN", "error": "no" }).to_string();
        let seen = leaves(&rooms, &[R1], move |_| Some(Reply::Status(500, no.clone()))).await;
        let said = seen.told[0].as_ref().unwrap_err();
        assert!(said.starts_with(refused), "{said}");
        assert_eq!(seen.stay, set([R1]), "{was}");

        for patience in [Some(Duration::from_secs(30)), None] {
            let silent =
                Box::new(move |request: &fake::Request| leaves_it(request).then_some(Reply::Never));
            let server = fake::Server::answering(rooms.clone(), silent).await;
            let (client, inside) = fake::own_client(&server, patience).await;
            let (manager, mut events) = commands(&client, &LeftRooms::default()).await;
            let mut manager = manager.with_crypto(inside);
            let command = ManageCmd::Leave { room_id: R1.into() };
            let answer = unanswered(&server, &mut manager, &mut events, command, leaves_it);
            let said = told(answer.await.0);
            assert_eq!(
                said,
                format!("{unsure}{}", crate::matrix::requests::TOO_SLOW)
            );
            manager.stop();
        }
    }
}

/// Both say so, the newer room and the older one, and we are in both.
#[tokio::test]
async fn a_room_takes_the_older_ones_along_as_far_as_each_names_the_one_after_it() {
    let last = || fake::joined(false, vec![]);
    let was_left = {
        let mut room = after(R0, fake::left(false));
        let state = room["state"]["events"].as_array_mut().unwrap();
        state.push(goes_on_in(R2));
        room
    };
    let invited = {
        let mut room = after(R0, fake::invited(false));
        let state = room["invite_state"]["events"].as_array_mut().unwrap();
        state.push(goes_on_in(R2));
        room
    };
    for (what, rooms, goes) in [
        (
            "each names the next",
            json!({ "join": {
                R2: after(R1, last()), R1: after(R0, replaced_by(R2)), R0: replaced_by(R1),
            } }),
            &[R2, R1, R0][..],
        ),
        (
            "the older one is as it was",
            json!({ "join": { R2: after(R1, last()), R1: last() } }),
            &[R2],
        ),
        (
            "the older one goes on in another",
            json!({ "join": { R2: after(R1, last()), R1: replaced_by(R3), R3: last() } }),
            &[R2],
        ),
        (
            "one in the middle is as it was",
            json!({ "join": {
                R3: after(R2, last()), R2: after(R1, replaced_by(R3)),
                R1: after(R0, last()), R0: replaced_by(R1),
            } }),
            &[R3, R2],
        ),
        (
            "one in the middle was left before",
            json!({
                "join": { R2: after(R1, last()), R0: replaced_by(R1) },
                "leave": { R1: was_left },
            }),
            &[R2],
        ),
        (
            "one in the middle is an invitation",
            json!({
                "join": { R2: after(R1, last()), R0: replaced_by(R1) },
                "invite": { R1: invited },
            }),
            &[R2],
        ),
        (
            "the older one is not known",
            json!({ "join": { R2: after(R1, last()) } }),
            &[R2],
        ),
    ] {
        let mut stay: BTreeSet<String> = BTreeSet::new();
        for was in ["join", "invite"] {
            let there = rooms[was].as_object().into_iter();
            stay.extend(there.flat_map(|rooms| rooms.keys().cloned()));
        }
        stay.retain(|room| !goes.contains(&room.as_str()));
        let seen = leaves(&rooms, &goes[..1], as_usual).await;
        assert_eq!(seen.told, [Ok(())], "{what}");
        assert_eq!(seen.ways, [WayOut::Leave], "{what}");
        assert_eq!(seen.warned, [goes.len() > 1], "{what}");
        assert_eq!(seen.left, goes, "{what}");
        let goes: BTreeSet<String> = goes.iter().map(|&room| room.to_owned()).collect();
        assert_eq!(seen.stay, stay, "{what}");
        assert_eq!(seen.forgotten, goes, "{what}");
        assert_eq!(seen.gone, goes, "{what}");
    }
}

/// What the user is told is about the room that was asked for. Without that nothing else goes.
#[tokio::test]
async fn an_older_room_that_cannot_be_left_stays_and_the_others_go() {
    let rooms = json!({ "join": {
        R2: after(R1, fake::joined(false, vec![])), R1: after(R0, replaced_by(R2)),
        R0: replaced_by(R1),
    } });
    let refused = |status: u16, code: &str| {
        Reply::Status(
            status,
            json!({ "errcode": code, "error": "no" }).to_string(),
        )
    };
    for (which, reply) in [
        (R1, refused(500, "M_UNKNOWN")),
        (R1, Reply::Never),
        (R1, refused(403, "M_FORBIDDEN")),
        (R2, refused(500, "M_UNKNOWN")),
        (R2, refused(403, "M_FORBIDDEN")),
    ] {
        // Who may not leave a room is not in it.
        let is_out = matches!(reply, Reply::Status(403, _));
        let what = format!("{which}, out: {is_out}");
        let answer = move |room: &str| (room == which).then(|| reply.clone());
        let seen = leaves(&rooms, &[R2], answer).await;
        if which == R2 && !is_out {
            let said = seen.told[0].as_ref().unwrap_err();
            assert!(said.starts_with("Could not leave: "), "{said}");
            assert_eq!(seen.left, [R2], "{what}");
            assert_eq!(seen.stay, set([R0, R1, R2]), "{what}");
            assert_eq!(seen.forgotten, set([]), "{what}");
            assert_eq!(seen.gone, set([]), "{what}");
            continue;
        }
        assert_eq!(seen.told, [Ok(())], "{what}");
        assert_eq!(seen.left, [R2, R1, R0], "{what}");
        let stays = if is_out { set([]) } else { set([R1]) };
        let goes = if is_out {
            set([R0, R1, R2])
        } else {
            set([R0, R2])
        };
        assert_eq!(seen.stay, stays, "{what}");
        assert_eq!(seen.forgotten, goes, "{what}");
        assert_eq!(seen.gone, goes, "{what}");
    }
}

#[tokio::test]
async fn a_room_that_is_left_twice_at_once_is_left_and_no_other_one() {
    let rooms = json!({
        "invite": { R1: after(R0, fake::invited(false)) },
        "join": { R0: fake::joined(false, vec![]) },
    });
    let seen = leaves(&rooms, &[R1, R1], as_usual).await;
    assert_eq!(seen.told, [Ok(()), Ok(())]);
    assert!(seen.left.iter().all(|room| room == R1), "{:?}", seen.left);
    assert_eq!(seen.stay, set([R0]));
    assert_eq!(seen.gone, set([R1]));
}

#[test]
fn the_way_back_goes_to_each_room_once_and_not_on_for_ever() {
    let name = |n: usize| OwnedRoomId::try_from(format!("!r{n}:localhost")).unwrap();
    // Room 0 is the newest; the oldest came after room `oldest_after`, if after any.
    for (rooms, oldest_after, goes) in [
        (1, None, 0),
        (1, Some(0), 0),
        (2, Some(0), 1),
        (3, Some(0), 2),
        (3, Some(1), 2),
        (CHAIN_MAX + 1, None, CHAIN_MAX),
        (CHAIN_MAX + 3, None, CHAIN_MAX),
    ] {
        // (Each is asked about by its name alone.)
        let before = |room: &RoomId| {
            let at = (0..rooms).find(|&n| name(n) == room).unwrap();
            (at + 1 < rooms)
                .then_some(at + 1)
                .or(oldest_after)
                .map(name)
        };
        let expected: Vec<OwnedRoomId> = (1..=goes).map(name).collect();
        assert_eq!(
            back_from(&name(0), before),
            expected,
            "{rooms} rooms, the oldest after {oldest_after:?}"
        );
    }
}

/// However often a room was replaced: one that the list still shows is not left with another.
#[test]
fn the_rooms_left_with_one_are_those_that_the_room_list_leaves_out_for_it() {
    // Room 0 is the newest.
    let name = |n: usize| format!("!r{n}:localhost");
    for rooms in [1, 2, 50, CHAIN_MAX, CHAIN_MAX + 1, CHAIN_MAX + 2, 101, 120] {
        let lineage = |n: usize| Lineage {
            tombstoned: n > 0,
            successor: n.checked_sub(1).map(name),
            predecessor: (n + 1 < rooms).then(|| name(n + 1)),
            ..Lineage::default()
        };
        let all: Vec<(String, Lineage)> = (0..rooms).map(|n| (name(n), lineage(n))).collect();
        let hidden = superseded(all.iter().map(|(id, lineage)| (id.as_str(), lineage, true)));
        let before = |room: &RoomId| {
            let (_, lineage) = all.iter().find(|(id, _)| id == room.as_str()).unwrap();
            lineage
                .predecessor
                .as_deref()
                .map(|id| id.try_into().unwrap())
        };
        let go = back_from(&OwnedRoomId::try_from(name(0)).unwrap(), before);
        let go = go.iter().map(ToString::to_string).collect();
        assert_eq!(hidden, go, "{rooms} rooms");
    }
}

/// Runs the test `child` of this program with `case` in a process of its own, with an end to its
/// time and to its memory, and gives what it printed.
async fn apart(child: &str, case: &str, time: Duration) -> String {
    // In KiB; a system that knows no such limit goes without. (And no core file of that size.)
    let limited = "ulimit -c 0; ulimit -v 8000000 2>/dev/null; exec \"$0\" \"$@\"";
    let mut program = tokio::process::Command::new("sh");
    program
        .args(["-c", limited])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", child, "--include-ignored"])
        .args(["--nocapture", "--test-threads=1"])
        .env(CHILD, case)
        .kill_on_drop(true);
    let output = tokio::time::timeout(time, program.output()).await;
    let output = output.unwrap_or_else(|_| panic!("{case}: it did not come to an end"));
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{case}: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Does nothing unless [`apart`] asks for it.
#[tokio::test]
async fn child_that_declines_an_invitation_in_a_ring() {
    let rooms = match std::env::var(CHILD).as_deref() {
        Ok("itself") => json!({ R0: after(R0, fake::invited(false)) }),
        Ok("each other") => json!({
            R0: after(R1, fake::invited(false)), R1: after(R0, fake::invited(false)),
        }),
        Ok(_) | Err(_) => return,
    };
    let seen = leaves(&json!({ "invite": rooms }), &[R0], as_usual).await;
    println!("told {:?}, left {:?};", seen.told, seen.left);
}

/// The room that an invitation says came before can be the room itself, or one that says the same
/// of this one.
#[tokio::test]
async fn an_invitation_in_a_ring_of_rooms_is_declined() {
    for case in ["itself", "each other"] {
        let child = "matrix::manage::leaving::tests::child_that_declines_an_invitation_in_a_ring";
        let said = apart(child, case, Duration::from_secs(30)).await;
        let expected = format!("told [Ok(())], left [{R0:?}];");
        assert!(said.contains(&expected), "{case}: {said}");
    }
}

/// The sync tells of the rooms once and has no news after that.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_that_was_left_goes_from_the_room_list_before_the_sync_says_so() {
    use crate::matrix::left::testing::BOB;
    use crate::matrix::verify::tests::worker_paths;
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixEventRx, RoomSummary, SecretStoreMode, WorkerOptions,
        spawn_with,
    };

    async fn listed(
        events: &mut MatrixEventRx,
        ready: impl Fn(&[RoomSummary]) -> bool,
    ) -> BTreeSet<String> {
        let list = async {
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::Rooms(rooms) if ready(&rooms) => return rooms,
                    MatrixEvent::LoginFailed(e) | MatrixEvent::Error(e) => panic!("{e}"),
                    _ => {}
                }
            }
        };
        let list = tokio::time::timeout(Duration::from_secs(20), list).await;
        let list = list.expect("the list is not as it is to be");
        list.into_iter().map(|room| room.id).collect()
    }
    let created = |before: Option<&str>| {
        let mut content = json!({ "creator": BOB, "room_version": "10" });
        if let Some(before) = before {
            content["predecessor"] = json!({ "room_id": before, "event_id": "$last" });
        }
        fake::state("m.room.create", "", content)
    };
    let us = |membership: &str| {
        let sender = if membership == "invite" {
            BOB
        } else {
            fake::ME
        };
        let mut us = fake::state(
            "m.room.member",
            fake::ME,
            json!({ "membership": membership }),
        );
        us["sender"] = json!(sender);
        us
    };
    let joined = |mut state: Vec<Value>| {
        state.push(us("join"));
        json!({ "name": "Rats", "initial": true, "bump_stamp": 1, "required_state": state,
                "timeline": [] })
    };
    let rooms = json!({
        R0: joined(vec![created(None)]),
        R1: { "initial": true, "bump_stamp": 2, "invite_state": [created(Some(R0)), us("invite")] },
        R2: joined(vec![created(Some(R3))]),
        R3: joined(vec![created(None), goes_on_in(R2)]),
    });
    let sync = fake::syncing(move |answer| (answer == 0).then(|| rooms.clone()));
    let server = fake::Server::answering(json!({}), Box::new(sync)).await;
    let root = crate::matrix::test_folder("leaving");
    let options = WorkerOptions::agent(SecretStoreMode::File);
    let (worker, mut events) = spawn_with(worker_paths(&root, "leaving"), options);
    worker.send(MatrixCmd::LoginPassword {
        homeserver: server.url.clone(),
        username: "alice".into(),
        password: String::from("pw").into(),
    });
    let first = listed(&mut events, |rooms| rooms.len() == 4).await;
    assert_eq!(first, set([R0, R1, R2, R3]));
    for (room, stay) in [(R1, set([R0, R2, R3])), (R2, set([R0]))] {
        let room_id = room.to_owned();
        worker.send(MatrixCmd::Manage(ManageCmd::Leave { room_id }));
        let is_there = |rooms: &[RoomSummary]| rooms.iter().any(|there| there.id == room);
        let wanted = stay.len();
        let left = listed(&mut events, |rooms| {
            !is_there(rooms) && rooms.len() == wanted
        });
        assert_eq!(left.await, stay, "without {room}");
    }
    worker.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(&root);
}
