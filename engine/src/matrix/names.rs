//! What a room is called, and the picture of a chat that was not accepted yet.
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
//!
//! The same way the SDK's name gets old when somebody else is invited in place of the first:
//! Continuwuity tells of them in the timeline only, which the SDK does not take in. The app
//! does, a moment later (see `late_members`), and has the names of just these rooms read
//! again. (Tuwunel 2.1 sends the members among the room's state, and the SDK's name is right.)
//!
//! The picture of a direct chat is that of the other one, which the servers send with the
//! `heroes`. Of somebody who is only invited it is in their invitation, if their server put it
//! there: it is taken from the same look into the store as the name, and nobody is asked for it.
//!
//! What stays: `late_members` leaves out rooms that are not encrypted. There the name of the
//! first stays until the room's members are fetched anew.

use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::{OwnedMxcUri, OwnedRoomId, OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, RoomDisplayName, RoomHero, RoomMemberships, RoomState};
use matrix_sdk_base::Room;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::room_list_service::RoomListItem;

use super::late_members::Saved;
use super::left::LeftRooms;
use super::room_queue::RoomQueue;
use super::safety::safe_mxc;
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
    let direct = || {
        let people = only_counted(room, &name)?;
        let known = direct_with(room);
        // Which of the bots are in the room only the store can tell: all of them, as a rule.
        let people = people.min(room.active_members_count().saturating_sub(bots(room)));
        (!known.is_empty()).then(|| called_after(known, people))
    };
    direct().unwrap_or(name).to_string()
}

/// The room's name, read from the store where the SDK has its own from there or has only counted
/// who is in the room.
pub(super) async fn room_name(room: &Room) -> String {
    match by_members(room).await.and_then(|read| read.known) {
        Some(known) => known.name,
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

/// How many bridges' bots and the like the room says it has (its `service_members`).
fn bots(room: &Room) -> u64 {
    room.service_members().map_or(0, |bots| bots.len() as u64)
}

/// The number of people in `room` by the SDK, if its `name` for it says nothing else.
///
/// The SDK leaves out the room's bots, but only those it finds: among the `heroes`, or
/// without any among the members in the store. So it may have left out any number of them.
/// Somebody whose name is "2 people" is taken for a count, until the store was asked.
fn only_counted(room: &Room, name: &RoomDisplayName) -> Option<u64> {
    let RoomDisplayName::Calculated(text) = name else {
        return None;
    };
    let people: u64 = text.split(' ').next()?.parse().ok()?;
    let all = room.active_members_count();
    let counted = (all.saturating_sub(bots(room))..=all).contains(&people);
    (counted && *name == called_after(Vec::new(), people)).then_some(people)
}

/// Whether the store may know more by now than the SDK's `name` for `room` says: the SDK has
/// only counted, or it has the name from the store itself, as that was when the server last
/// told of the room. It asks the store where the server names nobody (but bots): while nobody
/// else has joined.
fn from_the_store(room: &Room, name: &RoomDisplayName) -> bool {
    if only_counted(room, name).is_some() {
        return true;
    }
    if !matches!(name, RoomDisplayName::Calculated(_)) || room.state() != RoomState::Joined {
        return false;
    }
    let bots = room.service_members().unwrap_or_default();
    // (The counts first: the rest is a copy of all that is known of the room.)
    room.joined_members_count() <= 1 + bots.len() as u64
        && (room.clone_info().heroes().iter()).all(|hero| bots.contains(&hero.user_id))
}

/// What a room with so many `people` is called after those of them who are `known`, each with
/// their name; and with nobody known. We are one more than those.
fn called_after(mut known: Vec<(OwnedUserId, String)>, people: u64) -> RoomDisplayName {
    let people = people.max(known.len() as u64 + 1);
    known.sort_unstable_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    known.truncate(NAMED);
    let heroes = known.into_iter().map(|(user_id, name)| RoomHero {
        user_id,
        display_name: Some(name),
        avatar_url: None,
    });
    Room::compute_display_name_with_fields(None, None, heroes.collect(), people)
}

/// What somebody is called whose `name` is this: by their id, if that shows nothing.
fn shown(user: &UserId, name: &str) -> String {
    let name = sanitize_line(name);
    if is_blank(&name) {
        sanitize_line(user.localpart())
    } else {
        name.trim().to_owned()
    }
}

/// Whom the account's list of direct chats has `room` with. It has no names, only ids.
fn direct_with(room: &Room) -> Vec<(OwnedUserId, String)> {
    let bots = room.service_members().unwrap_or_default();
    let people = room.direct_targets().into_iter();
    let people = people.filter_map(|person| person.into_user_id());
    let people = people.filter(|user| user != room.own_user_id() && !bots.contains(user));
    people
        .map(|user| {
            let name = shown(&user, "");
            (user, name)
        })
        .collect()
}

/// What the store knows of the people in a room.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Known {
    /// What the room is called after them.
    name: String,
    /// The picture of the only other one, if they sent an address of one: anything else is none.
    pub picture: Option<OwnedMxcUri>,
}

impl Known {
    /// What is shown while nobody is known.
    fn by_the_sdk(name: &RoomDisplayName) -> Self {
        Self {
            name: name.to_string(),
            picture: None,
        }
    }
}

/// What was read of a room, and when: it holds for as long as the SDK says the same.
#[derive(Clone, PartialEq, Eq)]
struct Read {
    by_the_sdk: RoomDisplayName,
    /// How many were in the room, bots and all.
    people: u64,
    /// The store had the list of its members, and it was not given up since.
    whole: bool,
    /// If any of its members is known.
    known: Option<Known>,
    /// The last try to read it came to nothing. What is known is from before.
    failed: bool,
}

impl Read {
    /// Nothing yet, of `room` as it is; `None` if the store has nothing to add to its name.
    fn begun(room: &Room) -> Option<Self> {
        let by_the_sdk = by_the_sdk(room);
        let people = room.active_members_count();
        let asks = people <= PEOPLE && from_the_store(room, &by_the_sdk);
        asks.then(|| Self {
            by_the_sdk,
            people,
            whole: room.are_members_synced(),
            known: None,
            failed: false,
        })
    }

    /// Whether `other` is of the same room as it was at this time.
    fn stands(&self, other: &Self) -> bool {
        self.people == other.people && self.by_the_sdk == other.by_the_sdk
    }

    /// Whether the store can tell no more of the room as it is `now` than this has. (With the list
    /// of members there may be more of them than were known without.)
    fn is_all(&self, now: &Self) -> bool {
        self.stands(now) && (self.whole || !now.whole)
    }

    /// What is shown of the room now, but for the person in the list of direct chats.
    fn shows(&self) -> Known {
        let known = self.known.clone();
        known.unwrap_or_else(|| Known::by_the_sdk(&self.by_the_sdk))
    }
}

/// What `room` is called after its members, as far as the store has them; `None` if they could
/// not be read, or if the store has nothing to add to the room's name.
async fn by_members(room: &Room) -> Option<Read> {
    let mut read = Read::begun(room)?;
    let members = room.members(RoomMemberships::ACTIVE).await.ok()?;
    let bots = room.service_members().unwrap_or_default();
    let (bots, people): (Vec<_>, Vec<_>) =
        (members.iter()).partition(|member| bots.contains(member.user_id()));
    let others = people.into_iter();
    let others = others.filter(|member| member.user_id() != room.own_user_id());
    let others: Vec<_> = others.collect();
    let people = read.people.saturating_sub(bots.len() as u64);
    let picture = match others[..] {
        [only] if people <= 2 => {
            let address = only.avatar_url();
            let address = address.filter(|address| safe_mxc(address).is_some());
            address.map(ToOwned::to_owned)
        }
        _ => None,
    };
    let known = others.iter().map(|member| {
        let user = member.user_id();
        (user.to_owned(), shown(user, member.name()))
    });
    let known: Vec<_> = known.collect();
    if !known.is_empty() {
        let name = called_after(known, people).to_string();
        read.known = Some(Known { name, picture });
    }
    Some(read)
}

/// What came of reading the room `id` by `read`: nothing either if that panicked.
async fn answered(
    id: OwnedRoomId,
    read: impl Future<Output = Option<Read>>,
) -> (OwnedRoomId, Option<Read>) {
    let read = crate::crash::catch_unwind_future(read).await;
    (id, read.ok().flatten())
}

/// The rooms of the list `rooms`, without those that the user left here.
pub(super) fn still_there<'a>(
    rooms: &'a Vector<RoomListItem>,
    left: &'a LeftRooms,
) -> impl Iterator<Item = &'a Room> {
    let there = rooms.iter().filter(|room| !left.gone(room));
    there.map(|room| &***room)
}

/// The names of the room list. Those that only the store can tell are read in the
/// background, a few at a time, and kept: no list waits for them, and none reads them again.
/// Which ones is found by a walk over the list ([`Self::look`]); a name that was read has the
/// next one read from a queue ([`Self::go_on`]), without another walk.
#[derive(Default)]
pub(super) struct Names {
    read: HashMap<OwnedRoomId, Read>,
    /// The rooms whose name is being read, as they were when that began.
    asked: HashMap<OwnedRoomId, Read>,
    /// The rooms whose name is to be read again, whatever was read before.
    again: HashSet<OwnedRoomId>,
    /// The rooms whose name is to be read when there is a place, in the order of the list. (Each
    /// is read as it is by then.) None of them is in `asked`.
    waiting: RoomQueue<Room>,
    /// The rooms that were read since [`Self::go_on`] or [`Self::look`]: no more than were read
    /// at a time.
    ended: Vec<OwnedRoomId>,
    reading: rt::JoinSet<(OwnedRoomId, Option<Read>)>,
}

impl Names {
    const AT_ONCE: usize = 4;

    /// The name of `room` as far as it is known.
    pub fn of(&self, room: &Room) -> String {
        let known = self.known(room).map(|known| known.name.clone());
        known.unwrap_or_else(|| room_display_name(room))
    }

    /// What was read of the people in `room`, where the SDK does not know them.
    pub fn known(&self, room: &Room) -> Option<&Known> {
        let read = self.read.get(room.room_id())?;
        let same =
            read.people == room.active_members_count() && read.by_the_sdk == by_the_sdk(room);
        read.known.as_ref().filter(|_| same)
    }

    /// The store has other people in the rooms that `saved` says than before; if it does not
    /// say all of them, it may be any. [`Self::go_on`] is to follow, or [`Self::look`].
    pub fn told(&mut self, saved: Saved) {
        self.again.extend(saved.rooms);
        if saved.others {
            let known = self.read.keys().chain(self.asked.keys());
            self.again.extend(known.cloned());
        }
    }

    /// Has the names read that the store can tell by now, those of the first `rooms` first, and
    /// forgets the rooms that are not among them. `news`: something of the rooms has changed, so
    /// one that the store could not tell or that failed is read again, and one that the SDK goes
    /// on counting because the server names a bot. (It costs as much as there are rooms.)
    pub fn look<'a>(&mut self, rooms: impl Iterator<Item = &'a Room>, news: bool) {
        let mut before = std::mem::take(&mut self.read);
        let mut told = std::mem::take(&mut self.again);
        // Who waited goes on waiting, in the place that its room has in the list now.
        told.extend(self.waiting.take());
        // (Every room is held against what was read of it.)
        self.ended.clear();
        for room in rooms {
            let Some(now) = Read::begun(room) else {
                continue;
            };
            let id = room.room_id();
            let read = before.remove(id).filter(|read| read.stands(&now));
            let unsure =
                |read: &Read| read.failed || (read.known.is_none() && now.whole) || bots(room) > 0;
            let again = told.contains(id) || (news && read.as_ref().is_some_and(unsure));
            let wanted = again || !read.as_ref().is_some_and(|read| read.is_all(&now));
            if let Some(mut read) = read {
                read.whole &= now.whole;
                self.read.insert(id.to_owned(), read);
            }
            if !wanted {
                continue;
            }
            if !self.asked.contains_key(id) {
                self.waiting.push(id.to_owned(), room.clone());
            } else if again {
                self.again.insert(id.to_owned());
            }
        }
        self.read_next(|_| true);
    }

    /// Has the next names read, without a look at the other rooms: those that [`Self::told`]
    /// says, and what waits since [`Self::look`]. To be called when a name was read.
    pub fn go_on(&mut self, client: &Client, left: &LeftRooms) {
        for id in std::mem::take(&mut self.ended) {
            // Its members can have come while it was read, or others: then it is read again.
            let Some(room) = client.get_room(&id) else {
                continue;
            };
            let read = self.read.get(&id);
            if Read::begun(&room).is_some_and(|now| !read.is_some_and(|read| read.is_all(&now))) {
                self.again.insert(id);
            }
        }
        for id in std::mem::take(&mut self.again) {
            if self.asked.contains_key(&id) {
                // What is being read can be older than that: it is read again afterwards.
                self.again.insert(id);
            } else if let Some(room) = client.get_room(&id) {
                self.waiting.push(id, Room::clone(&room));
            }
        }
        // (The list, which `look` goes by, has none of these.)
        let gone = |room: &Room| {
            matches!(room.state(), RoomState::Left | RoomState::Banned)
                || left.gone_as(room.room_id(), room.state())
        };
        self.read_next(|room| !gone(room));
    }

    /// Reads the names of the next rooms that wait, as long as there is a place; one that is not
    /// `there` any more loses its turn.
    fn read_next(&mut self, there: impl Fn(&Room) -> bool) {
        while self.reading.len() < Self::AT_ONCE {
            let Some((id, room)) = self.waiting.pop() else {
                return;
            };
            let Some(now) = Read::begun(&room).filter(|_| there(&room)) else {
                continue;
            };
            self.asked.insert(id.clone(), now);
            self.reading
                .spawn(answered(id, async move { by_members(&room).await }));
        }
    }

    /// What is left of the room `id` now that it could not be read as it was `asked` for:
    /// what was known before, if as many were in the room then.
    fn unread(&self, id: &RoomId, asked: Read) -> Read {
        let before = self.read.get(id).filter(|before| before.stands(&asked));
        Read {
            known: before.and_then(|before| before.known.clone()),
            failed: true,
            ..asked
        }
    }

    /// Resolves when a room was read, never while none is: whether the list has another name or
    /// picture to show. [`Self::go_on`] is to follow.
    pub async fn finished(&mut self) -> bool {
        if self.reading.is_empty() {
            std::future::pending::<()>().await;
        }
        let mut found = false;
        if let Some(Ok((id, read))) = self.reading.join_next().await
            && let Some(asked) = self.asked.remove(&id)
        {
            let read = read.unwrap_or_else(|| self.unread(&id, asked));
            let before = self.read.get(&id).filter(|before| before.stands(&read));
            let before = before.map_or_else(|| Known::by_the_sdk(&read.by_the_sdk), Read::shows);
            found = before != read.shows();
            self.ended.push(id.clone());
            self.read.insert(id, read);
        }
        // Whoever ended without an answer does not say for which room: that is known once
        // the others are through. It is asked for again when there is news.
        if self.reading.is_empty() {
            for (id, asked) in std::mem::take(&mut self.asked) {
                let read = self.unread(&id, asked);
                self.read.insert(id, read);
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use matrix_sdk::Client;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::MxcUri;
    use matrix_sdk::ruma::api::client::membership::leave_room;
    use matrix_sdk::ruma::events::StateEventType;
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
    const CARL: &str = "@carl:localhost";
    const BOT: &str = "@bot:localhost";
    const CHAT: &str = "!chat:localhost";
    const GROUP: &str = "!group:localhost";
    const PICTURE: &str = "mxc://localhost/bob";

    fn direct_chats() -> Value {
        json!({ "type": "m.direct", "content": { BOB: [CHAT] } })
    }

    fn member(person: &str, membership: &str, name: &str) -> Value {
        let content = json!({ "membership": membership, "displayname": name });
        fake::state("m.room.member", person, content)
    }

    /// `member` with a picture at this address.
    fn pictured(mut member: Value, address: &str) -> Value {
        member["content"]["avatar_url"] = json!(address);
        member
    }

    /// The members of a room, as the server lists them: we are in it, and `others`.
    fn members(room: &str, others: Vec<Value>) -> String {
        let mut chunk = vec![member(fake::ME, "join", "Alice")];
        chunk.extend(others);
        for event in &mut chunk {
            event["room_id"] = json!(room);
        }
        json!({ "chunk": chunk }).to_string()
    }

    fn is_for_members(request: &fake::Request, room: &str) -> bool {
        request.path.contains(room) && request.path.ends_with("/members")
    }

    /// How many are in a room, as a sync answer says it.
    fn summary(joined: u64, invited: u64) -> Value {
        json!({ "m.joined_member_count": joined, "m.invited_member_count": invited })
    }

    /// A client at a server whose answer `n` to a sync tells `rooms[n]`, and that lists the
    /// members of a room as `list` does.
    async fn client_with(
        rooms: Vec<Value>,
        list: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
    ) -> (fake::Server, Client) {
        let joined = rooms.into_iter().map(|rooms| json!({ "join": rooms }));
        client_told(joined.collect(), list).await
    }

    /// The same with rooms that were joined, left and all the others.
    async fn client_told(
        rooms: Vec<Value>,
        list: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
    ) -> (fake::Server, Client) {
        let told = AtomicUsize::new(0);
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if request.path.ends_with("/sync") {
                    let n = told.fetch_add(1, Ordering::SeqCst);
                    let sync = json!({
                        "next_batch": format!("s{n}"),
                        "account_data": { "events": [direct_chats()] },
                        "rooms": rooms.get(n)?,
                    });
                    return Some(fake::Reply::Json(sync.to_string()));
                }
                let room = request.path.strip_suffix("/members")?;
                let room = room.rsplit('/').next()?.to_owned();
                Some(fake::Reply::Json(members(&room, list(&room))))
            }),
        )
        .await;
        let client = fake::client(&server).await;
        (server, client)
    }

    /// Two rooms without a name, of which the sync says only how many people are invited: a
    /// direct chat with bob, and a room with two others.
    async fn two_rooms() -> (fake::Server, Client) {
        let room = |invited: u64| {
            let mut room = fake::joined(false, vec![]);
            room["summary"] = summary(1, invited);
            room
        };
        let quiet = json!({ CHAT: room(1) });
        let answers = vec![json!({ CHAT: room(1), GROUP: room(2) }), quiet];
        client_with(answers, |room| {
            if room == CHAT {
                return vec![member(BOB, "invite", "Bob Rat")];
            }
            // (One name draws nothing, the other turns the rest of its line around.)
            vec![
                member("@dora:localhost", "invite", "\u{200b}"),
                member(CARL, "invite", "\u{202e}Carl\n"),
            ]
        })
        .await
    }

    /// [`Names::finished`], of something that is being read: a test does not wait for ever.
    async fn reads(names: &mut Names) -> bool {
        let read = tokio::time::timeout(Duration::from_secs(20), names.finished());
        read.await.expect("nothing is being read")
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
        // Without a list of members the store knows nobody, and is not asked over and over.
        names.look(all(), true);
        assert_eq!(names.asked.len(), 2);
        assert!(!reads(&mut names).await && !reads(&mut names).await);
        names.look(all(), true);
        assert!(names.asked.is_empty());
        assert_eq!(names.of(&rooms[0]), "bob");
        assert_eq!(names.of(&rooms[1]), "3 people");

        for room in &rooms {
            room.sync_members().await.unwrap();
        }
        names.look(all(), true);
        assert_eq!(names.asked.len(), 2);
        // Nobody waits for them meanwhile.
        assert_eq!(names.of(&rooms[0]), "bob");
        assert_eq!(names.of(&rooms[1]), "3 people");
        assert!(reads(&mut names).await && reads(&mut names).await);
        assert_eq!(names.of(&rooms[0]), "Bob Rat");
        assert_eq!(names.of(&rooms[1]), "Carl, dora");
        // A list of members that is fetched anew may have somebody else.
        rooms[0].mark_members_missing();
        names.look(all(), true);
        assert!(names.asked.is_empty());
        rooms[0].sync_members().await.unwrap();
        names.look(all(), true);
        assert_eq!(names.asked.len(), 1);
        assert!(!reads(&mut names).await);
        // They are kept, whatever else changes, until the rooms are gone from the list.
        names.look(all(), true);
        assert!(names.asked.is_empty());
        names.look(std::iter::empty(), true);
        assert!(names.read.is_empty());
    }

    /// Whether the server names the bot, as the only other one who has joined, or the store
    /// has it, or it is known only by the room's word for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bridges_bot_is_left_out_of_a_name_and_of_the_number_of_people() {
        for (named, there, counted) in [
            (true, false, "2 people"),
            (false, true, "2 people"),
            (false, false, "3 people"),
        ] {
            let bots = json!({ "service_members": [BOT] });
            let mut state = vec![fake::state("io.element.functional_members", "", bots)];
            if there {
                state.push(member(BOT, "join", "The bridge"));
            }
            let mut chat = fake::joined(false, state);
            chat["summary"] = summary(2, 1);
            if named {
                chat["summary"]["m.heroes"] = json!([BOT]);
            }
            let (_server, client) = client_with(vec![json!({ CHAT: chat })], |_| {
                let bot = member(BOT, "join", "The bridge");
                vec![bot, member(BOB, "invite", "Bob Rat")]
            })
            .await;
            let chat = room(&client, CHAT);
            assert_eq!(sdk(&chat).as_deref(), Some(counted));
            assert_eq!(room_display_name(&chat), "bob", "{counted}");
            chat.sync_members().await.unwrap();
            assert_eq!(sdk(&chat).as_deref(), Some(counted));
            assert_eq!(room_name(&chat).await, "Bob Rat", "{counted}");
            let mut names = Names::default();
            names.look(std::iter::once(&*chat), true);
            assert!(reads(&mut names).await);
            assert_eq!(names.of(&chat), "Bob Rat", "{counted}");
        }
    }

    /// As with a chat that was accepted: that of the only other one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_chat_that_was_not_accepted_yet_has_the_picture_of_who_was_invited() {
        let bob = || pictured(member(BOB, "invite", "Bob Rat"), PICTURE);
        let bot = pictured(member(BOT, "join", "The bridge"), "mxc://localhost/bot");
        for (what, others, picture) in [
            ("bob", vec![bob()], Some(PICTURE)),
            ("bob and a bot", vec![bob(), bot], Some(PICTURE)),
            ("no picture", vec![member(BOB, "invite", "Bob Rat")], None),
            (
                "two others",
                vec![bob(), member(CARL, "invite", "Carl")],
                None,
            ),
        ] {
            let bots = others.iter().filter(|it| it["state_key"] == BOT).count() as u64;
            let service = json!({ "service_members": [BOT] });
            let service = fake::state("io.element.functional_members", "", service);
            let mut chat = fake::joined(false, if bots > 0 { vec![service] } else { vec![] });
            chat["summary"] = summary(1 + bots, others.len() as u64 - bots);
            if bots > 0 {
                chat["summary"]["m.heroes"] = json!([BOT]);
            }
            let list = move |_: &str| others.clone();
            let (_server, client) = client_with(vec![json!({ CHAT: chat })], list).await;
            let chat = room(&client, CHAT);
            chat.sync_members().await.unwrap();
            let mut names = Names::default();
            names.look(std::iter::once(&*chat), true);
            assert!(reads(&mut names).await, "{what}");
            let known = names.known(&chat).unwrap();
            let shown = known.picture.as_ref().map(|address| address.as_str());
            assert_eq!(shown, picture, "{what}");
        }
    }

    /// Where the server sends the invitation with the room, the SDK has the name by itself. An
    /// address of something else is no picture, and the list is not made again for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_is_something_to_show_also_when_the_name_was_there() {
        for (address, shown) in [(PICTURE, true), ("https://elsewhere.example/bob", false)] {
            let bob = pictured(member(BOB, "invite", "Bob Rat"), address);
            let mut chat = fake::joined(false, vec![bob]);
            chat["summary"] = summary(1, 1);
            let (_server, client) = client_with(vec![json!({ CHAT: chat })], |_| Vec::new()).await;
            let chat = room(&client, CHAT);
            assert_eq!(sdk(&chat).as_deref(), Some("Bob Rat"));
            let mut names = Names::default();
            names.look(std::iter::once(&*chat), true);
            assert_eq!(reads(&mut names).await, shown, "{address}");
            assert_eq!(names.of(&chat), "Bob Rat");
            let picture = &names.known(&chat).unwrap().picture;
            assert_eq!(picture.is_some(), shown, "{address}");
        }
    }

    /// Somebody else is invited in place of the one the chat was called after, and then that
    /// one has another name: as many people as before.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_read_does_not_outlive_the_members_it_was_read_from() {
        for bot in [false, true] {
            let told = |more: Vec<Value>, news: Vec<Value>| {
                let mut chat = fake::joined(false, more);
                if !news.is_empty() {
                    chat["state"]["events"] = json!([]);
                }
                chat["timeline"]["events"] = json!(news);
                chat["summary"] = summary(1 + u64::from(bot), 1);
                if bot {
                    chat["summary"]["m.heroes"] = json!([BOT]);
                }
                json!({ CHAT: chat })
            };
            let bots = json!({ "service_members": [BOT] });
            let state = fake::state("io.element.functional_members", "", bots);
            let state = if bot { vec![state] } else { Vec::new() };
            let answers = vec![
                told(state, vec![]),
                told(
                    vec![],
                    vec![
                        member(BOB, "leave", "Bob Rat"),
                        member(CARL, "invite", "Carl"),
                    ],
                ),
                told(vec![], vec![member(CARL, "invite", "Carla")]),
            ];
            let (_server, client) = client_with(answers, move |_| {
                let mut others = vec![member(BOB, "invite", "Bob Rat")];
                if bot {
                    others.push(member(BOT, "join", "The bridge"));
                }
                others
            })
            .await;
            let chat = room(&client, CHAT);
            chat.sync_members().await.unwrap();
            let mut names = Names::default();
            names.look(std::iter::once(&*chat), true);
            assert!(reads(&mut names).await);
            assert_eq!(names.of(&chat), "Bob Rat");
            for name in ["Carl", "Carla"] {
                client.sync_once(SyncSettings::default()).await.unwrap();
                // Whom the store has the SDK asks itself with that answer, but where the
                // server names somebody, if only the bot.
                let by_the_sdk = if bot { "2 people" } else { name };
                assert_eq!(sdk(&chat).as_deref(), Some(by_the_sdk));
                names.look(std::iter::once(&*chat), true);
                assert_eq!(reads(&mut names).await, bot, "nothing new to show");
                assert_eq!(names.of(&chat), name, "{bot}");
            }
            // The same again is nothing to show.
            names.look(std::iter::once(&*chat), true);
            assert_eq!(names.asked.len(), usize::from(bot));
            if bot {
                assert!(!reads(&mut names).await);
            }
            assert_eq!(names.of(&chat), "Carla");
        }
    }

    /// Puts these member events of `room` into the store, and nobody hears of it.
    async fn save(room: &matrix_sdk::Room, people: Vec<Value>) {
        let mut changes = matrix_sdk::StateChanges::default();
        let state = changes.state.entry(room.room_id().to_owned()).or_default();
        let members = state.entry(StateEventType::RoomMember).or_default();
        for person in people {
            let who = person["state_key"].as_str().unwrap().to_owned();
            members.insert(who, serde_json::from_value(person).unwrap());
        }
        let saved = room.client().state_store().save_changes(&changes).await;
        saved.unwrap();
    }

    /// Continuwuity tells of who comes and goes in the timeline alone. The SDK leaves that
    /// alone; the app saves it (`late_members`), and the SDK's name is older than the store.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_is_read_again_when_somebody_was_saved_behind_the_sdks_back() {
        let (_server, client) = two_rooms().await;
        let chat = room(&client, CHAT);
        chat.sync_members().await.unwrap();
        let save = async |people: Vec<Value>| save(&chat, people).await;
        let mut names = Names::default();
        let once = || std::iter::once(&*chat);
        names.look(once(), true);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Bob Rat");

        let told = || Saved {
            rooms: HashSet::from([chat.room_id().to_owned()]),
            others: false,
        };
        let carl = || {
            vec![
                member(BOB, "leave", "Bob Rat"),
                member(CARL, "invite", "Carl"),
            ]
        };
        save(carl()).await;
        names.told(told());
        names.look(once(), false);
        // Again while the first is being read: that may have missed it.
        names.told(told());
        names.look(once(), false);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Carl");
        names.look(once(), false);
        assert_eq!(names.asked.len(), 1);
        assert!(!reads(&mut names).await);
        names.look(once(), false);
        assert!(names.asked.is_empty());

        // With a name that the SDK has from the store, older than what is there now. After a
        // start nothing tells of that any more.
        let bob = vec![
            member(BOB, "invite", "Bob Rat"),
            member(CARL, "leave", "Carl"),
        ];
        save(bob).await;
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(sdk(&chat).as_deref(), Some("Bob Rat"));
        save(carl()).await;
        let mut names = Names::default();
        assert_eq!(names.of(&chat), "Bob Rat");
        names.look(once(), true);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Carl");
        assert_eq!(room_name(&chat).await, "Carl");
        assert_eq!(sdk(&chat).as_deref(), Some("Bob Rat"));
        // Back again: the name that the SDK has is news.
        let bob = vec![
            member(BOB, "invite", "Bob Rat"),
            member(CARL, "leave", "Carl"),
        ];
        save(bob).await;
        names.told(told());
        names.look(once(), false);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Bob Rat");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_name_is_read_again_when_not_all_rooms_are_said_that_changed() {
        let (_server, client) = two_rooms().await;
        let rooms = [room(&client, CHAT), room(&client, GROUP)];
        for room in &rooms {
            room.sync_members().await.unwrap();
        }
        let all = || rooms.iter().map(|room| &**room);
        let mut names = Names::default();
        // The one was read, the other is being read.
        names.look(all().take(1), true);
        assert!(reads(&mut names).await);
        names.look(all(), true);
        for room in &rooms {
            save(
                room,
                vec![member(BOB, "leave", ""), member(CARL, "invite", "Carla")],
            )
            .await;
        }
        names.told(Saved {
            rooms: HashSet::new(),
            others: true,
        });
        names.look(all(), false);
        while !names.asked.is_empty() {
            reads(&mut names).await;
            names.look(all(), false);
        }
        assert_eq!(names.of(&rooms[0]), "Carla");
        assert_eq!(names.of(&rooms[1]), "Carla, dora");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_is_known_stays_while_the_store_cannot_be_read() {
        let (_server, client) = two_rooms().await;
        let chat = room(&client, CHAT);
        chat.sync_members().await.unwrap();
        let told = || Saved {
            rooms: HashSet::from([chat.room_id().to_owned()]),
            others: false,
        };
        let once = || std::iter::once(&*chat);
        let mut names = Names::default();
        names.look(once(), true);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Bob Rat");

        // The store files an event that it cannot read, and stumbles over it from then on.
        let broken = fake::state("m.room.member", BOB, json!({ "membership": 5 }));
        save(&chat, vec![broken]).await;
        assert!(chat.members(RoomMemberships::ACTIVE).await.is_err());
        names.told(told());
        names.look(once(), false);
        assert!(!reads(&mut names).await, "nothing new to show");
        assert_eq!(names.of(&chat), "Bob Rat");
        // It is tried again, not over and over but when there is news.
        names.look(once(), false);
        assert!(names.asked.is_empty());
        save(&chat, vec![member(BOB, "invite", "Bobby")]).await;
        names.look(once(), true);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Bobby");
        names.look(once(), true);
        assert!(names.asked.is_empty());

        // The store can be read, and nobody is there: the name goes.
        save(&chat, vec![member(BOB, "leave", "Bobby")]).await;
        names.told(told());
        names.look(once(), false);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "bob");
    }

    /// Whether the reading panicked, or its task was gone before it could say for which room.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_is_known_stays_when_reading_it_again_breaks_off() {
        let (_server, client) = two_rooms().await;
        let chat = room(&client, CHAT);
        chat.sync_members().await.unwrap();
        let once = || std::iter::once(&*chat);
        let mut shown = Vec::new();
        for panics in [true, false] {
            let mut names = Names::default();
            names.look(once(), true);
            assert!(reads(&mut names).await);
            let id = chat.room_id().to_owned();
            let now = Read::begun(&chat).unwrap();
            names.asked.insert(id.clone(), now);
            if panics {
                names.reading.spawn(answered(id, async { panic!() }));
            } else {
                names.reading.spawn(std::future::pending()).abort();
            }
            reads(&mut names).await;
            shown.push(names.of(&chat));
            names.look(once(), false);
            assert!(names.asked.is_empty());
            names.look(once(), true);
            assert_eq!(names.asked.len(), 1);
        }
        assert_eq!(shown, ["Bob Rat", "Bob Rat"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reading_that_ends_without_an_answer_keeps_nobodys_place() {
        let (_server, client) = two_rooms().await;
        let rooms = [room(&client, CHAT), room(&client, GROUP)];
        for room in &rooms {
            room.sync_members().await.unwrap();
        }
        let all = || rooms.iter().map(|room| &**room);
        let mut names = Names::default();
        let now = Read::begun(&rooms[0]).unwrap();
        for n in 0..Names::AT_ONCE {
            let id = format!("!gone{n}:localhost");
            names.asked.insert(id.try_into().unwrap(), now.clone());
            names.reading.spawn(std::future::pending()).abort();
        }
        for _ in 0..Names::AT_ONCE {
            assert!(!reads(&mut names).await);
        }
        names.look(all(), true);
        assert_eq!(names.asked.len(), 2);
        assert!(reads(&mut names).await && reads(&mut names).await);
        assert_eq!(names.of(&rooms[0]), "Bob Rat");

        // One that ended so is not asked for over and over, only when there is news.
        names.read.clear();
        names
            .asked
            .insert(rooms[0].room_id().to_owned(), now.clone());
        names.reading.spawn(std::future::pending()).abort();
        assert!(!reads(&mut names).await);
        names.look(std::iter::once(&*rooms[0]), false);
        assert!(names.asked.is_empty());
        names.look(std::iter::once(&*rooms[0]), true);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&rooms[0]), "Bob Rat");

        // A name belongs to the number of people it was read with, not to the number there
        // was when it was asked for.
        names.read.clear();
        let more = Read { people: 3, ..now };
        names.asked.insert(rooms[0].room_id().to_owned(), more);
        let chat = rooms[0].clone();
        names.reading.spawn(async move {
            let read = by_members(&chat).await;
            (chat.room_id().to_owned(), read)
        });
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&rooms[0]), "Bob Rat");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_first_rooms_of_the_list_are_read_first_and_none_that_was_left() {
        let ids = (0..10).map(|n| format!("!r{n}:localhost"));
        let ids: Vec<OwnedRoomId> = ids.map(|id| id.try_into().unwrap()).collect();
        let mut all = json!({});
        for id in &ids {
            all[id.as_str()] = fake::joined(false, vec![]);
            all[id.as_str()]["summary"] = summary(1, 1);
        }
        let (_server, client) =
            client_with(vec![all], |_| vec![member(BOB, "invite", "Bob Rat")]).await;
        let mut rooms = Vector::new();
        for id in &ids {
            let room = client.get_room(id).unwrap();
            room.sync_members().await.unwrap();
            rooms.push_back(RoomListItem::from(room));
        }
        let left = LeftRooms::default();
        left.mark(&ids[1]);
        let mut names = Names::default();
        names.look(still_there(&rooms, &left), true);
        let mut asked: Vec<_> = names.asked.keys().cloned().collect();
        asked.sort_unstable();
        assert_eq!(asked, [0, 2, 3, 4].map(|n| ids[n].clone()));
    }

    /// A walk over the list for each name that was read would be rooms times rooms in the first
    /// login of a big account.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_read_has_the_next_one_read_without_a_look_at_the_list() {
        let (_server, client, ids) = twelve().await;
        let rooms: Vec<_> = ids.iter().map(|id| client.get_room(id).unwrap()).collect();
        let left = LeftRooms::default();
        let mut names = Names::default();
        names.look(rooms.iter().map(|room| &**room), true);
        assert_eq!((names.asked.len(), names.waiting.len()), (4, 8));
        // Meanwhile one that waits is left, and somebody else is in the first.
        left.mark(&ids[11]);
        let people = vec![
            member(BOB, "leave", "Bob Rat"),
            member(CARL, "invite", "Carl"),
        ];
        save(&rooms[0], people).await;
        names.told(Saved {
            rooms: HashSet::from([ids[0].clone()]),
            others: false,
        });
        names.go_on(&client, &left);
        while !names.reading.is_empty() {
            reads(&mut names).await;
            names.go_on(&client, &left);
        }
        assert!(names.again.is_empty() && names.asked.is_empty() && names.waiting.len() == 0);
        let read: Vec<_> = rooms.iter().map(|room| names.of(room)).collect();
        assert_eq!(read[0], "Carl");
        assert_eq!(read[1..11], ["Bob Rat"; 10]);
        assert!(!names.read.contains_key(&ids[11]));
    }

    /// Twelve rooms that are called after their members, as the store has them.
    async fn twelve() -> (fake::Server, Client, Vec<OwnedRoomId>) {
        let ids = (0..12).map(|n| format!("!r{n}:localhost"));
        let ids: Vec<OwnedRoomId> = ids.map(|id| id.try_into().unwrap()).collect();
        let mut all = json!({});
        for id in &ids {
            all[id.as_str()] = fake::joined(false, vec![]);
            all[id.as_str()]["summary"] = summary(1, 1);
        }
        let (server, client) =
            client_with(vec![all], |_| vec![member(BOB, "invite", "Bob Rat")]).await;
        for id in &ids {
            room(&client, id.as_str()).sync_members().await.unwrap();
        }
        (server, client, ids)
    }

    /// While four names are read, members come to the others again and again: each of these is
    /// read once, and no more of them wait than there are.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_waits_is_read_once_however_often_somebody_came() {
        let (_server, client, ids) = twelve().await;
        let rooms: Vec<_> = ids.iter().map(|id| client.get_room(id).unwrap()).collect();
        let left = LeftRooms::default();
        let mut names = Names::default();
        names.look(rooms.iter().map(|room| &**room), true);
        for _ in 0..50 {
            names.told(Saved {
                rooms: ids[4..].iter().cloned().collect(),
                others: false,
            });
            names.go_on(&client, &left);
        }
        assert_eq!((names.asked.len(), names.waiting.len()), (4, 8));
        let mut read = 0;
        while !names.reading.is_empty() {
            reads(&mut names).await;
            names.go_on(&client, &left);
            read += 1;
        }
        assert_eq!(read, 12);
        assert_eq!(names.waiting.len(), 0);
        assert!(names.again.is_empty() && names.asked.is_empty() && names.ended.is_empty());
        assert!(rooms.iter().all(|room| names.of(room) == "Bob Rat"));
    }

    /// We were removed from a room, or left it from another device, before its turn: the list has
    /// it no longer, and its members are not read.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_name_is_read_of_a_room_that_we_are_out_of() {
        for membership in ["leave", "ban"] {
            let mut chat = fake::joined(false, vec![]);
            chat["summary"] = summary(1, 1);
            let out = member(fake::ME, membership, "Alice");
            let answers = vec![
                json!({ "join": { CHAT: chat } }),
                json!({ "leave": { CHAT: { "timeline": { "events": [out] } } } }),
            ];
            let (_server, client) =
                client_told(answers, |_| vec![member(BOB, "invite", "Bob Rat")]).await;
            let chat = room(&client, CHAT);
            let told = || Saved {
                rooms: HashSet::from([chat.room_id().to_owned()]),
                others: false,
            };
            let left = LeftRooms::default();
            let mut names = Names::default();
            names.told(told());
            names.go_on(&client, &left);
            assert_eq!(names.asked.len(), 1);
            client.sync_once(SyncSettings::default()).await.unwrap();
            // (This kind of sync says no more of a ban than that we are out.)
            assert_eq!(chat.state(), RoomState::Left);
            assert!(Read::begun(&chat).is_some(), "it is still only counted");
            let mut names = Names::default();
            names.told(told());
            names.go_on(&client, &left);
            assert!(
                names.asked.is_empty() && names.waiting.len() == 0,
                "{membership}"
            );
        }
    }

    /// Waits until the room list has `room` under this `name` and with this `picture`; what it
    /// had before.
    async fn listed(
        events: &mut MatrixEventRx,
        room: &str,
        name: &str,
        picture: Option<&str>,
    ) -> Vec<(String, Option<String>)> {
        let mut had = Vec::new();
        let wait = async {
            loop {
                match events.recv().await.expect("the worker stopped") {
                    MatrixEvent::Rooms(rooms) => {
                        let Some(now) = rooms.into_iter().find(|there| there.id == room) else {
                            continue;
                        };
                        let now = (now.name, now.avatar);
                        if now.0 == name && now.1.as_deref() == picture {
                            return;
                        }
                        if had.last() != Some(&now) {
                            had.push(now);
                        }
                    }
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    _ => {}
                }
            }
        };
        let came = tokio::time::timeout(Duration::from_secs(30), wait).await;
        assert!(came.is_ok(), "never {name:?} with {picture:?}, but {had:?}");
        had
    }

    /// The whole worker, at a server like Continuwuity: it says nothing of who is invited until
    /// it is asked for the members. Later the first declines and somebody else is invited, which
    /// it tells in the timeline only. (The next one's picture is at an address of their own.)
    #[tokio::test(flavor = "multi_thread")]
    async fn the_room_list_calls_a_chat_that_was_not_accepted_yet_after_the_person() {
        let carl = || {
            let carl = member(CARL, "invite", "Carl");
            pictured(carl, "https://elsewhere.example/carl")
        };
        let another = Arc::new(AtomicUsize::new(0));
        let (step, listed_by) = (another.clone(), another.clone());
        let sync = fake::syncing(move |at| {
            let mut chat = json!({
                "joined_count": 1,
                "invited_count": 1,
                "heroes": [],
                "timeline": [],
            });
            if at == 0 {
                chat["initial"] = json!(true);
                chat["is_dm"] = json!(true);
                let algorithm = json!({ "algorithm": "m.megolm.v1.aes-sha2" });
                chat["required_state"] = json!([
                    fake::state("m.room.create", "", json!({ "room_version": "10" })),
                    fake::state("m.room.encryption", "", algorithm),
                ]);
            } else if at == 1 && step.load(Ordering::SeqCst) == 1 {
                chat["timeline"] = json!([member(BOB, "leave", "Bob Rat"), carl()]);
            } else {
                return None;
            }
            Some(json!({ CHAT: chat }))
        });
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if is_for_members(request, CHAT) {
                    let list = match listed_by.load(Ordering::SeqCst) {
                        0 => vec![pictured(member(BOB, "invite", "Bob Rat"), PICTURE)],
                        _ => vec![member(BOB, "leave", "Bob Rat"), carl()],
                    };
                    return Some(fake::Reply::Late(members(CHAT, list)));
                }
                let answer = sync(request)?;
                let fake::Reply::Json(body) = &answer else {
                    return Some(answer);
                };
                // With every answer of the sync the account's list of direct chats.
                let mut body: Value = serde_json::from_str(body).ok()?;
                if body["pos"].is_string() {
                    let lists = json!({ "global": [direct_chats()] });
                    body["extensions"] = json!({ "account_data": lists });
                }
                Some(fake::Reply::Json(body.to_string()))
            }),
        )
        .await;
        let root = crate::matrix::test_folder("names");
        let options = WorkerOptions::agent(SecretStoreMode::File);
        let (handle, mut events) = spawn_with(worker_paths(&root, "names"), options);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        listed(&mut events, CHAT, "Bob Rat", Some(PICTURE)).await;
        another.store(1, Ordering::SeqCst);
        listed(&mut events, CHAT, "Carl", None).await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The list of members comes while a name is read without it. What was read is old then, and
    /// it is read again, also if nothing else changes any more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_is_read_again_when_the_members_came_while_it_was_read() {
        let (_server, client) = two_rooms().await;
        let chat = room(&client, CHAT);
        let left = LeftRooms::default();
        let mut names = Names::default();
        let before = Read::begun(&chat).unwrap();
        let id = chat.room_id().to_owned();
        names.asked.insert(id.clone(), before.clone());
        names.reading.spawn(async move { (id, Some(before)) });
        chat.sync_members().await.unwrap();
        names.look(std::iter::once(&*chat), true);
        assert!(!reads(&mut names).await);
        names.go_on(&client, &left);
        assert!(reads(&mut names).await);
        assert_eq!(names.of(&chat), "Bob Rat");
        // Once is enough.
        names.go_on(&client, &left);
        assert!(names.asked.is_empty());
    }

    /// The whole worker again. A chat comes in with many other rooms, when the names are not looked
    /// at with each change (`RoomsDue`): its members are asked for all the same, and it is called
    /// after them. (All in one answer: nothing here depends on how soon a second one comes.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_chat_that_comes_with_many_rooms_at_once_has_its_name_too() {
        let create = || fake::state("m.room.create", "", json!({ "room_version": "10" }));
        let sync = fake::syncing(move |at| {
            let room = |name: &str| {
                json!({
                    "initial": true,
                    "name": name,
                    "timeline": [],
                    "required_state": [create(), member(fake::ME, "join", "Alice")],
                })
            };
            match at {
                0 => Some(json!({ "!first:localhost": room("First") })),
                1 => {
                    let mut rooms = json!({});
                    for n in 0..200 {
                        rooms[format!("!r{n}:localhost")] = room("One of many");
                    }
                    rooms[CHAT] = json!({
                        "initial": true,
                        "joined_count": 1,
                        "invited_count": 1,
                        "heroes": [],
                        "timeline": [],
                        "required_state": [create()],
                    });
                    Some(rooms)
                }
                _ => None,
            }
        });
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                if is_for_members(request, CHAT) {
                    let bob = member(BOB, "invite", "Bob Rat");
                    return Some(fake::Reply::Json(members(CHAT, vec![bob])));
                }
                sync(request)
            }),
        )
        .await;
        let root = crate::matrix::test_folder("names-many");
        let options = WorkerOptions::agent(SecretStoreMode::File);
        let (handle, mut events) = spawn_with(worker_paths(&root, "names-many"), options);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        listed(&mut events, CHAT, "Bob Rat", None).await;
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// We left a room, an answer that was on its way brought it back, which the list does not
    /// show, and then we joined it again. That is no news to the SDK's list of rooms. The name is
    /// read all the same, and at once: the session looks again whenever members came, but here
    /// those of two other rooms are on their way, which can take minutes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_that_was_left_and_is_back_has_its_name_at_once() {
        const SLOW: [&str; 2] = ["!slow1:localhost", "!slow2:localhost"];
        let back = Arc::new(AtomicUsize::new(0));
        let step = back.clone();
        let create = || fake::state("m.room.create", "", json!({ "room_version": "10" }));
        let sync = fake::syncing(move |at| {
            // Named by the server is only a bot, so the SDK does no more than count.
            let bots = json!({ "service_members": [BOT] });
            let chat = json!({
                "initial": true,
                "joined_count": 2,
                "invited_count": 1,
                "heroes": [{ "user_id": BOT }],
                "timeline": [],
                "required_state": [
                    create(),
                    fake::state("io.element.functional_members", "", bots),
                    member(fake::ME, "join", "Alice"),
                    member(BOT, "join", "The bridge"),
                    member(BOB, "invite", "Bob Rat"),
                ],
            });
            match at {
                0 => {
                    let mut rooms = json!({ CHAT: chat });
                    for room in SLOW {
                        // Without a word that we are in it: its members are asked for.
                        rooms[room] = json!({
                            "initial": true,
                            "name": "Slow",
                            "timeline": [],
                            "required_state": [create()],
                        });
                    }
                    Some(rooms)
                }
                1 if step.load(Ordering::SeqCst) == 1 => Some(json!({ CHAT: chat })),
                _ => None,
            }
        });
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| {
                // Those of the chat are asked for as well when the session looks for our own
                // membership before the SDK has saved it. They must not keep a place.
                if is_for_members(request, CHAT) {
                    let bot = member(BOT, "join", "The bridge");
                    let bob = member(BOB, "invite", "Bob Rat");
                    return Some(fake::Reply::Json(members(CHAT, vec![bot, bob])));
                }
                if request.path.ends_with("/members") {
                    return Some(fake::Reply::Never);
                }
                if request.path.contains("/join/") {
                    return Some(fake::Reply::Json(json!({ "room_id": CHAT }).to_string()));
                }
                sync(request)
            }),
        )
        .await;
        let until = async |what: &str, came: &dyn Fn(&fake::Request) -> bool| {
            let wait = async {
                while !server.requests().iter().any(came) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let wait = tokio::time::timeout(Duration::from_secs(20), wait).await;
            if wait.is_err() {
                let asked = server.requests().into_iter().map(|request| request.path);
                let asked: Vec<_> = asked.filter(|path| path.ends_with("/members")).collect();
                panic!("not asked: {what}, only for the members of {asked:?}");
            }
        };
        let root = crate::matrix::test_folder("names-back");
        let options = WorkerOptions::agent(SecretStoreMode::File);
        let (handle, mut events) = spawn_with(worker_paths(&root, "names-back"), options);
        handle.send(MatrixCmd::LoginPassword {
            homeserver: server.url.clone(),
            username: "alice".into(),
            password: String::from("pw").into(),
        });
        listed(&mut events, CHAT, "Bob Rat", None).await;
        for room in SLOW {
            until(room, &|request| is_for_members(request, room)).await;
        }
        let room_id = CHAT.to_owned();
        handle.send(MatrixCmd::Manage(ManageCmd::Leave { room_id }));
        wait_for(&mut events, "that it was left", |event| {
            matches!(
                event,
                MatrixEvent::Manage(ManageEvent::Left { result: Ok(()), .. })
            )
        })
        .await;
        back.store(1, Ordering::SeqCst);
        // The answer was taken in when the next one is asked for, and a moment later the
        // session has seen to it.
        until("the next answer", &|r| r.query.contains("pos=2")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        handle.send(MatrixCmd::Manage(ManageCmd::Join {
            request: 1,
            target: CHAT.to_owned(),
            via: Vec::new(),
        }));
        let named = listed(&mut events, CHAT, "Bob Rat", None);
        let named = tokio::time::timeout(Duration::from_secs(10), named).await;
        assert!(named.is_ok(), "it waits for the members of the others");
        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Alice starts a direct chat with somebody who does not accept it: her room list has the
    /// person's name and picture, and so has that of a device that logs in later. Both have the
    /// next one's when the first declines and she invites somebody else.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_chat_that_was_not_accepted_yet_has_the_persons_name_at_a_server() {
        let (server, alice, alice_pass, _, _) = test_server_and_accounts();
        let token = std::env::var("MATRIX_RAT_TEST_REG_TOKEN").unwrap_or("devtoken".into());
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let since = since.unwrap().as_millis();
        let (mut people, mut pictures) = (Vec::new(), Vec::new());
        for name in ["Nora Rat", "Otto Rat"] {
            let login = format!("names_{}_{since}_{}", std::process::id(), people.len());
            let person =
                register_and_login_test_user(&server, &login, "pass1234", &token, false).await;
            person.account().set_display_name(Some(name)).await.unwrap();
            let picture = format!("mxc://localhost/{login}");
            let address = <&MxcUri>::from(picture.as_str());
            let account = person.account();
            account.set_avatar_url(Some(address)).await.unwrap();
            people.push(person);
            pictures.push(picture);
        }
        let id = |n: usize| people[n].user_id().unwrap().to_string();

        let mut first = ServerWorker::login("names-1", &server, &alice, &alice_pass).await;
        wait_for(&mut first.events, "the first answer", |event| {
            matches!(event, MatrixEvent::CaughtUp)
        })
        .await;
        first.manage(ManageCmd::DirectChat {
            request: 1,
            create: true,
            user_id: id(0),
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
        let had = listed(&mut first.events, &chat, "Nora Rat", Some(&pictures[0])).await;
        eprintln!("the device that started it had before: {had:?}");

        let mut later = ServerWorker::login("names-2", &server, &alice, &alice_pass).await;
        let had = listed(&mut later.events, &chat, "Nora Rat", Some(&pictures[0])).await;
        eprintln!("the device that came later had before: {had:?}");

        let room_id: OwnedRoomId = chat.clone().try_into().unwrap();
        let declines = leave_room::v3::Request::new(room_id);
        people[0].send(declines).await.unwrap();
        first.manage(ManageCmd::Invite {
            request: 3,
            room_id: chat.clone(),
            user_id: id(1),
            share: false,
            despite: None,
        });
        for device in [&mut first, &mut later] {
            let had = listed(&mut device.events, &chat, "Otto Rat", Some(&pictures[1])).await;
            eprintln!("before the next one's name it had: {had:?}");
        }

        later.cleanup(&[]).await;
        first.cleanup(&[chat]).await;
        for person in people {
            let _ = person.matrix_auth().logout().await;
        }
    }
}
