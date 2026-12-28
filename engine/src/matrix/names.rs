//! What a room is called.
//!
//! One without a name of its own is called after the people in it. The SDK works that out
//! when a sync answer has something of the room, and keeps it. Of somebody who is only
//! invited it may know nothing then: the servers name only people who have joined
//! (`heroes`), and Continuwuity (26.11) does not send the invitation itself either. All the
//! SDK can do is count, "2 people", and it stays at that when it has the list of members,
//! until the server sends something of the room again (as after it was opened).
//!
//! So such a room is called here after its members as the store has them by now, and until
//! that has them after the person whom the account's list of direct chats has it with.

use std::collections::HashMap;

use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId};
use matrix_sdk::{RoomDisplayName, RoomHero, RoomMemberships};
use matrix_sdk_base::Room;

use crate::rt;
use crate::text::{is_blank, sanitize_line};

/// What the SDK calls a room of which it knows neither a name nor another member: so may one
/// that has just come into the list, for a moment.
pub(crate) const UNNAMED_ROOM: &str = "Empty Room";

/// How many of the people a name has, as in the SDK's. The others are counted.
const NAMED: usize = 5;

/// The members of a room with more people than this are not read for its name.
const PEOPLE: u64 = 100;

/// The room's name as far as it can be told at once, without a look at the store.
pub(super) fn room_display_name(room: &Room) -> String {
    let name = by_the_sdk(room);
    let direct = || Some(called_after(direct_with(room), only_counted(room, &name)?));
    direct().unwrap_or(name).to_string()
}

/// The room's name, read from the store where the SDK has only counted who is in it.
pub(super) async fn room_name(room: &Room) -> String {
    match by_members(room).await {
        Some(name) => name,
        None => room_display_name(room),
    }
}

/// The room's name as the SDK knows it, without mutating its cache.
///
/// Returns `room.cached_display_name()` when present. Otherwise computes a provisional
/// name purely from a single `RoomInfo` snapshot via
/// [`matrix_sdk_base::Room::compute_display_name_with_fields`], never calling
/// `Room::display_name()` (whose read-await-write races sync's `update_for_rooms` and
/// can overwrite a freshly-synced `Named(..)` with `Empty`).
fn by_the_sdk(room: &Room) -> RoomDisplayName {
    if let Some(name) = room.cached_display_name() {
        return name;
    }
    let info = room.clone_info();
    Room::compute_display_name_with_fields(
        info.name().map(str::to_owned),
        info.canonical_alias(),
        info.heroes().to_vec(),
        info.active_members_count(),
    )
}

/// The number of people in `room`, if its `name` by the SDK says nothing else.
fn only_counted(room: &Room, name: &RoomDisplayName) -> Option<u64> {
    if !matches!(name, RoomDisplayName::Calculated(_)) {
        return None;
    }
    // The SDK leaves out a bridge's bot and the like, where the room says that it is one.
    let service = room.service_members().map_or(0, |members| {
        let info = room.clone_info();
        let heroes = info.heroes().iter();
        let service = heroes.filter(|hero| members.contains(&hero.user_id));
        service.count() as u64
    });
    let people = room.active_members_count().saturating_sub(service);
    (*name == called_after(Vec::new(), people)).then_some(people)
}

/// What a room with so many `people` is called after those of them who are `known`, each with
/// their name; and with nobody known.
fn called_after(mut known: Vec<(OwnedUserId, String)>, people: u64) -> RoomDisplayName {
    known.sort_unstable_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    known.truncate(NAMED);
    let heroes = known.into_iter().map(|(user_id, name)| RoomHero {
        user_id,
        display_name: Some(name),
        avatar_url: None,
    });
    Room::compute_display_name_with_fields(None, None, heroes.collect(), people)
}

/// Whether `user` is somebody to call `room` after: neither us nor a bridge's bot.
fn counts(room: &Room, user: &OwnedUserId) -> bool {
    let service = room.service_members();
    user != room.own_user_id() && !service.is_some_and(|members| members.contains(user))
}

/// Whom the account's list of direct chats has `room` with. It has no names, only ids.
fn direct_with(room: &Room) -> Vec<(OwnedUserId, String)> {
    let people = room.direct_targets().into_iter();
    let people = people.filter_map(|person| person.into_user_id());
    let people = people.filter(|user| counts(room, user));
    people
        .map(|user| {
            let name = user.localpart().to_owned();
            (user, name)
        })
        .collect()
}

/// What `room`, in which the SDK has only counted the people, is called after its members, as
/// far as the store has them.
async fn by_members(room: &Room) -> Option<String> {
    let people = only_counted(room, &by_the_sdk(room))?;
    if people > PEOPLE {
        return None;
    }
    let members = room.members(RoomMemberships::ACTIVE).await.ok()?;
    let known: Vec<_> = members
        .iter()
        .map(|member| {
            let user = member.user_id().to_owned();
            let name = member.name();
            let name = if is_blank(&sanitize_line(name)) {
                user.localpart()
            } else {
                name
            };
            let name = name.to_owned();
            (user, name)
        })
        .filter(|(user, _)| counts(room, user))
        .collect();
    (!known.is_empty()).then(|| called_after(known, people).to_string())
}

/// The names of the room list. Those that only the store can tell are read in the
/// background, a few at a time, and kept: no list waits for them, and none reads them again.
#[derive(Default)]
pub(super) struct Names {
    /// By room: how many people were in it, and what it is called after them, if after any.
    read: HashMap<OwnedRoomId, (u64, Option<String>)>,
    /// The rooms whose name is being read.
    asked: HashMap<OwnedRoomId, u64>,
    reading: rt::JoinSet<(OwnedRoomId, Option<String>)>,
}

impl Names {
    const AT_ONCE: usize = 4;

    /// The name of `room` as far as it is known.
    pub fn of(&self, room: &Room) -> String {
        let read = || {
            let (then, name) = self.read.get(room.room_id())?;
            let people = only_counted(room, &by_the_sdk(room))?;
            (*then == people).then(|| name.clone()).flatten()
        };
        read().unwrap_or_else(|| room_display_name(room))
    }

    /// Has the names read that the store can tell by now. `news`: something of the rooms has
    /// changed, so one that it could not tell is asked for again.
    pub fn look<'a>(&mut self, rooms: impl Iterator<Item = &'a Room>, news: bool) {
        // Whose list of members is there, that is.
        let wanted: HashMap<OwnedRoomId, (u64, &Room)> = rooms
            .filter(|room| room.are_members_synced())
            .filter_map(|room| {
                let people = only_counted(room, &by_the_sdk(room))?;
                (people <= PEOPLE).then(|| (room.room_id().to_owned(), (people, room)))
            })
            .collect();
        self.read.retain(|id, (then, name)| {
            let same = wanted.get(id).is_some_and(|(people, _)| people == then);
            same && (name.is_some() || !news)
        });
        for (id, (people, room)) in wanted {
            if self.asked.len() >= Self::AT_ONCE {
                break;
            }
            if self.read.contains_key(&id) || self.asked.contains_key(&id) {
                continue;
            }
            self.asked.insert(id.clone(), people);
            let room = room.clone();
            self.reading.spawn(async move {
                let name = crate::crash::catch_unwind_future(by_members(&room)).await;
                (id, name.ok().flatten())
            });
        }
    }

    /// Resolves when a name was read, never while none is: whether the list has another one to
    /// show. [`Self::look`] is to follow.
    pub async fn finished(&mut self) -> bool {
        if self.reading.is_empty() {
            std::future::pending::<()>().await;
        }
        let Some(Ok((id, name))) = self.reading.join_next().await else {
            return false;
        };
        let Some(people) = self.asked.remove(&id) else {
            return false;
        };
        let found = name.is_some();
        self.read.insert(id, (people, name));
        found
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use matrix_sdk::Client;
    use matrix_sdk::ruma::RoomId;
    use serde_json::{Value, json};

    use super::*;
    use crate::matrix::collect::tests::register_and_login_test_user;
    use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
    use crate::matrix::manage::{ManageCmd, ManageEvent};
    use crate::matrix::spaces::fake;
    use crate::matrix::verify::tests::{wait_for, worker_paths};
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixEventRx, SecretStoreMode, WorkerOptions, spawn_with,
    };

    const BOB: &str = "@bob:localhost";
    const CHAT: &str = "!chat:localhost";
    const GROUP: &str = "!group:localhost";

    fn direct_chats() -> Value {
        json!({ "type": "m.direct", "content": { BOB: [CHAT] } })
    }

    /// The members of a room: we are in it, and each of `people` is invited.
    fn members(room: &str, people: &[(&str, Option<&str>)]) -> String {
        let mut chunk = vec![fake::state(
            "m.room.member",
            fake::ME,
            json!({ "membership": "join" }),
        )];
        for (person, name) in people {
            let mut content = json!({ "membership": "invite" });
            if let Some(name) = name {
                content["displayname"] = json!(name);
            }
            chunk.push(fake::state("m.room.member", person, content));
        }
        for event in &mut chunk {
            event["room_id"] = json!(room);
        }
        json!({ "chunk": chunk }).to_string()
    }

    fn is_for_members(request: &fake::Request, room: &str) -> bool {
        request.path.contains(room) && request.path.ends_with("/members")
    }

    /// Two rooms without a name, of which the sync says only how many people are invited: a
    /// direct chat with bob, and a room with two others.
    async fn two_rooms() -> (fake::Server, Client) {
        let room = |invited: u64| {
            let mut room = fake::joined(false, vec![]);
            room["summary"] = json!({
                "m.joined_member_count": 1,
                "m.invited_member_count": invited,
            });
            room
        };
        let sync = json!({
            "next_batch": "s1",
            "account_data": { "events": [direct_chats()] },
            "rooms": { "join": { CHAT: room(1), GROUP: room(2) } },
        })
        .to_string();
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                let answer = if request.path.ends_with("/sync") {
                    sync.clone()
                } else if is_for_members(request, CHAT) {
                    members(CHAT, &[(BOB, Some("Bob Rat"))])
                } else if is_for_members(request, GROUP) {
                    // (One name draws nothing.)
                    let people = [
                        ("@dora:localhost", Some("\u{200b}")),
                        ("@carl:localhost", Some("Carl")),
                    ];
                    members(GROUP, &people)
                } else {
                    return None;
                };
                Some(fake::Reply::Json(answer))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        (server, client)
    }

    fn room(client: &Client, id: &str) -> matrix_sdk::Room {
        client.get_room(<&RoomId>::try_from(id).unwrap()).unwrap()
    }

    /// What the SDK says of `room` by itself.
    fn sdk(room: &Room) -> Option<String> {
        room.cached_display_name().map(|name| name.to_string())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_chat_that_was_not_accepted_yet_is_called_after_who_was_invited() {
        let (_server, client) = two_rooms().await;
        let (chat, group) = (room(&client, CHAT), room(&client, GROUP));
        assert_eq!(sdk(&chat).as_deref(), Some("2 people"));
        assert_eq!(sdk(&group).as_deref(), Some("3 people"));
        // As the list of direct chats has it; of the other room nobody is known.
        assert_eq!(room_display_name(&chat), "bob");
        assert_eq!(room_name(&chat).await, "bob");
        assert_eq!(room_name(&group).await, "3 people");

        chat.sync_members().await.unwrap();
        group.sync_members().await.unwrap();
        // The SDK stays at its count (or this module could go).
        assert_eq!(sdk(&chat).as_deref(), Some("2 people"));
        assert_eq!(sdk(&group).as_deref(), Some("3 people"));
        assert_eq!(room_name(&chat).await, "Bob Rat");
        assert_eq!(room_name(&group).await, "Carl, dora");
        // Nothing that was read here is written into the SDK's own.
        assert_eq!(sdk(&chat).as_deref(), Some("2 people"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_list_reads_a_name_once_the_members_are_there() {
        let (_server, client) = two_rooms().await;
        let rooms = [room(&client, CHAT), room(&client, GROUP)];
        let mut names = Names::default();
        let all = || rooms.iter().map(|room| &**room);
        names.look(all(), true);
        assert!(names.asked.is_empty(), "no list of members is there");
        assert_eq!(names.of(&rooms[0]), "bob");

        for room in &rooms {
            room.sync_members().await.unwrap();
        }
        names.look(all(), true);
        assert_eq!(names.asked.len(), 2);
        // Nobody waits for them meanwhile.
        assert_eq!(names.of(&rooms[0]), "bob");
        assert_eq!(names.of(&rooms[1]), "3 people");
        assert!(names.finished().await && names.finished().await);
        assert_eq!(names.of(&rooms[0]), "Bob Rat");
        assert_eq!(names.of(&rooms[1]), "Carl, dora");
        // They are kept, whatever else changes, until the rooms are gone from the list.
        names.look(all(), true);
        assert!(names.asked.is_empty());
        names.look(std::iter::empty(), true);
        assert!(names.read.is_empty());
    }

    /// Waits until the room list has `room` under this `name`; the names it had before.
    async fn listed(events: &mut MatrixEventRx, room: &str, name: &str) -> Vec<String> {
        let mut had = Vec::new();
        let wait = async {
            loop {
                match events.recv().await.expect("the worker stopped") {
                    MatrixEvent::Rooms(rooms) => {
                        let Some(now) = rooms.into_iter().find(|there| there.id == room) else {
                            continue;
                        };
                        if now.name == name {
                            return;
                        }
                        if had.last() != Some(&now.name) {
                            had.push(now.name);
                        }
                    }
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        let came = tokio::time::timeout(Duration::from_secs(30), wait).await;
        assert!(came.is_ok(), "never called {name:?}, but {had:?}");
        had
    }

    /// The whole worker, at a server that says nothing of who is invited until it is asked for
    /// the members.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_list_calls_a_chat_that_was_not_accepted_yet_after_the_person() {
        let sync = fake::syncing(|at| {
            (at == 0).then(|| {
                json!({ CHAT: {
                    "initial": true,
                    "is_dm": true,
                    "joined_count": 1,
                    "invited_count": 1,
                    "heroes": [],
                    "timeline": [],
                    "required_state": [
                        fake::state("m.room.create", "", json!({ "room_version": "10" })),
                    ],
                } })
            })
        });
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if is_for_members(request, CHAT) {
                    let list = members(CHAT, &[(BOB, Some("Bob Rat"))]);
                    return Some(fake::Reply::Late(list));
                }
                sync(request)
            }),
        )
        .await;
        let root = std::env::temp_dir().join(format!("mr-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let options = WorkerOptions::agent(SecretStoreMode::File);
        let (handle, mut events) = spawn_with(worker_paths(&root, "names"), options);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        listed(&mut events, CHAT, "Bob Rat").await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Alice starts a direct chat with somebody who does not accept it: her room list has the
    /// person's name, and so has that of a device that logs in later.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_chat_that_was_not_accepted_yet_has_the_persons_name_at_a_server() {
        let (server, alice, alice_pass, _, _) = test_server_and_accounts();
        let token = std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or("devtoken".into());
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let since = since.unwrap().as_millis();
        let login = format!("names_{}_{since}", std::process::id());
        let person = register_and_login_test_user(&server, &login, "pass1234", &token, false).await;
        let name = "Nora Rat";
        person.account().set_display_name(Some(name)).await.unwrap();

        let mut first = ServerWorker::login("names-1", &server, &alice, &alice_pass).await;
        wait_for(&mut first.events, "the first answer", |event| {
            matches!(event, MatrixEvent::CaughtUp)
        })
        .await;
        first.manage(ManageCmd::DirectChat {
            request: 1,
            create: true,
            user_id: person.user_id().unwrap().to_string(),
        });
        let mut chat = None;
        wait_for(&mut first.events, "the chat", |event| {
            if let MatrixEvent::Manage(ManageEvent::Opened { request: 1, result }) = event {
                chat = Some(result.clone().unwrap());
            }
            chat.is_some()
        })
        .await;
        let chat = chat.unwrap();
        let had = listed(&mut first.events, &chat, name).await;
        eprintln!("the device that started it had before: {had:?}");

        let mut later = ServerWorker::login("names-2", &server, &alice, &alice_pass).await;
        let had = listed(&mut later.events, &chat, name).await;
        eprintln!("the device that came later had before: {had:?}");

        later.cleanup(&[]).await;
        first.cleanup(&[chat]).await;
        let _ = person.matrix_auth().logout().await;
    }
}
