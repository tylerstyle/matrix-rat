//! Rooms the account is in that a late sync answer makes look invited (or knocked).
//!
//! The server can put a sync answer together while the account is still invited to a
//! room, and that answer can arrive after the account has joined the room here. The SDK
//! then takes the invitation over the join, and the room looks invited. On a server that
//! never sends the account's own membership along with a room, nothing corrects that
//! later. (Continuwuity ignores the `$ME` of the room list's required state, so its later
//! answers about the room come as for a room the account is in, and the SDK keeps the
//! state it has for a room it knows.) The store keeps that state across restarts too.
//! Seen against a real server with a room joined right after the invitation: the SDK had
//! it as invited from then on, and its settings no longer showed as a member's
//! (`room_settings_join_rule_and_history_sync_to_member`). An invitation accepted in
//! another client stays an invitation here in the same way.
//!
//! The rules of rooms let nobody invite an account that is in the room, or let it knock
//! on it. The SDK still cannot tell a late invitation from a new one after the account
//! left, by its own hand or another's, as a sync need not tell of the leaving. The server
//! can tell. So a room that looks invited or knocked is looked up in the server's list of
//! the rooms the account is in. That happens after news of the room, and once at the
//! start of the session. A room on the list is marked joined again, as the SDK marks a
//! room joined here. The list is always asked for after the news came: an older list
//! could tell of a time before a real invitation.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::sync::RoomUpdates;
use matrix_sdk::{BoxFuture, Client, Room, RoomState};
use matrix_sdk_base::RoomInfoNotableUpdateReasons;
use tokio::sync::broadcast::{self, error::RecvError};

use crate::rt;
use crate::time::Instant;

/// More rooms than this are not remembered at once. Those settled (asked about, and not
/// joined) make room for new ones first.
const MOST: usize = 500;

/// How long to wait before asking about a room again, after `answers` answers that the
/// account is not in it. With no answers, this is the pause after a question that got no
/// answer at all. The pause grows, so a real invitation with a lot of news costs few
/// questions.
fn pause(answers: u8) -> Duration {
    match answers {
        0 => Duration::from_secs(10),
        1 => Duration::from_secs(30),
        2 => Duration::from_secs(60),
        _ => Duration::from_secs(5 * 60),
    }
}

struct Entry {
    /// News of the room came since it was last asked about.
    wanted: bool,
    /// When the room may be asked about (again).
    ask_at: Instant,
    /// The answers so far that the account is not in the room.
    answers: u8,
    /// The room is in the question on its way.
    asked: bool,
    /// An invitation or a knock came while the question was on its way. The answer may
    /// tell of a time before it, so it says nothing about this room.
    newer: bool,
}

/// The rooms that look invited or knocked, and where each stands with the server.
#[derive(Default)]
struct Looks {
    rooms: HashMap<OwnedRoomId, Entry>,
}

impl Looks {
    /// News of a room that looks invited or knocked. `fresh` is set when the news came
    /// with an invitation or a knock (its stripped state), and not only as news of a room
    /// the SDK already has as invited.
    fn seen(&mut self, room_id: &RoomId, fresh: bool, now: Instant) {
        if let Some(entry) = self.rooms.get_mut(room_id) {
            entry.wanted = true;
            entry.newer |= entry.asked && fresh;
            return;
        }
        if self.rooms.len() >= MOST {
            let settled = self
                .rooms
                .iter()
                .find(|(_, entry)| !entry.wanted && !entry.asked)
                .map(|(id, _)| id.clone());
            match settled {
                Some(id) => {
                    self.rooms.remove(&id);
                }
                None => return,
            }
        }
        self.rooms.insert(
            room_id.to_owned(),
            Entry {
                wanted: true,
                ask_at: now,
                answers: 0,
                asked: false,
                newer: false,
            },
        );
    }

    /// The room is joined or left as the SDK has it: nothing to ask.
    fn settled(&mut self, room_id: &RoomId) {
        self.rooms.remove(room_id);
    }

    /// Whether rooms are due to be asked about at `now`. If so, they are taken into the
    /// question that is now to be put.
    fn due(&mut self, now: Instant) -> bool {
        let mut any = false;
        for entry in self
            .rooms
            .values_mut()
            .filter(|entry| entry.wanted && !entry.asked && entry.ask_at <= now)
        {
            entry.wanted = false;
            entry.asked = true;
            entry.newer = false;
            any = true;
        }
        any
    }

    /// When the next room is due to be asked about, if any is waiting.
    fn next_due(&self) -> Option<Instant> {
        self.rooms
            .values()
            .filter(|entry| entry.wanted && !entry.asked)
            .map(|entry| entry.ask_at)
            .min()
    }

    /// Takes in the server's answer to the question: the rooms the account is in, or
    /// `None` if no answer came. Returns the rooms asked about that the server lists, so
    /// that they are joined again.
    fn answered(
        &mut self,
        on_server: Option<&HashSet<OwnedRoomId>>,
        now: Instant,
    ) -> Vec<OwnedRoomId> {
        let mut back = Vec::new();
        self.rooms.retain(|room_id, entry| {
            if !entry.asked {
                return true;
            }
            entry.asked = false;
            if entry.newer {
                entry.newer = false;
                entry.wanted = true;
                entry.ask_at = now;
                return true;
            }
            match on_server {
                Some(joined) if joined.contains(room_id) => {
                    back.push(room_id.clone());
                    false
                }
                Some(_) => {
                    entry.answers = entry.answers.saturating_add(1);
                    entry.ask_at = now + pause(entry.answers);
                    true
                }
                // No answer is not an answer: the room is asked about again after a pause.
                None => {
                    entry.wanted = true;
                    entry.ask_at = now + pause(entry.answers);
                    true
                }
            }
        });
        back
    }
}

/// What one sync answer says of the rooms. A room joined or left there needs nothing.
/// A room invited or knocked there is news, whether or not the answer brought an
/// invitation or a knock with it.
fn note(looks: &mut Looks, updates: &RoomUpdates, now: Instant) {
    for room_id in updates.joined.keys().chain(updates.left.keys()) {
        looks.settled(room_id);
    }
    for (room_id, room) in &updates.invited {
        looks.seen(room_id, !room.invite_state.events.is_empty(), now);
    }
    for (room_id, room) in &updates.knocked {
        looks.seen(room_id, !room.knock_state.events.is_empty(), now);
    }
}

/// Every room that looks invited or knocked now, as news that may bring an invitation.
/// Used at the start of the session, and after sync answers were missed.
fn look_at_all(client: &Client, looks: &mut Looks, now: Instant) {
    for room in client.rooms() {
        if matches!(room.state(), RoomState::Invited | RoomState::Knocked) {
            looks.seen(room.room_id(), true, now);
        }
    }
}

/// The question to the server: the rooms the account is in, or `None` if no answer came.
/// (matrix-sdk's `BoxFuture` is `Send` only outside the browser, where the client's
/// requests are not.)
type Question = BoxFuture<'static, Option<HashSet<OwnedRoomId>>>;

fn ask(client: &Client) -> Question {
    let client = client.clone();
    Box::pin(async move { super::left::server_joined(&client).await })
}

async fn answer(question: &mut Option<Question>) -> Option<HashSet<OwnedRoomId>> {
    match question {
        Some(question) => question.await,
        None => std::future::pending().await,
    }
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => rt::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

enum Turn {
    News(Result<RoomUpdates, RecvError>),
    Answer(Option<HashSet<OwnedRoomId>>),
    Due,
}

/// For the whole session: follows the sync answers in `updates`, and marks joined again
/// the rooms that look invited or knocked but that the server lists as joined. `updates`
/// is made before the sync starts, so that its first answers are not missed.
pub(super) async fn follow(client: Client, mut updates: broadcast::Receiver<RoomUpdates>) {
    let mut looks = Looks::default();
    look_at_all(&client, &mut looks, Instant::now());
    let mut question: Option<Question> = None;
    loop {
        // One question at a time, put after the news it is about has been taken in.
        if question.is_none() && looks.due(Instant::now()) {
            question = Some(ask(&client));
        }
        let next = if question.is_none() {
            looks.next_due()
        } else {
            None
        };
        let turn = tokio::select! {
            news = updates.recv() => Turn::News(news),
            joined = answer(&mut question) => Turn::Answer(joined),
            () = until(next) => Turn::Due,
        };
        match turn {
            Turn::News(Ok(rooms)) => note(&mut looks, &rooms, Instant::now()),
            // Answers were missed, and with them perhaps an invitation: every room that
            // looks invited or knocked is news.
            Turn::News(Err(RecvError::Lagged(_))) => {
                look_at_all(&client, &mut looks, Instant::now());
            }
            Turn::News(Err(RecvError::Closed)) => return,
            Turn::Answer(joined) => {
                question = None;
                let back = looks.answered(joined.as_ref(), Instant::now());
                join_again(&client, &back).await;
            }
            Turn::Due => {}
        }
    }
}

async fn join_again(client: &Client, rooms: &[OwnedRoomId]) {
    let mut marked = 0usize;
    for room_id in rooms {
        if let Some(room) = client.get_room(room_id)
            && mark_joined(&room).await
        {
            marked += 1;
        }
    }
    if marked > 0 {
        tracing::info!(
            rooms = marked,
            "rooms that looked invited or knocked are joined, as the server lists them"
        );
    }
}

/// Marks `room` joined as the SDK does for a room joined here (`BaseClient::room_joined`),
/// if it still looks invited or knocked. This is done under the store's lock, so no sync
/// answer is worked in meanwhile. Returns whether the room was marked.
async fn mark_joined(room: &Room) -> bool {
    if !matches!(room.state(), RoomState::Invited | RoomState::Knocked) {
        return false;
    }
    let mut marked = false;
    let saved = room
        .update_and_save_room_info(|mut info| {
            if matches!(info.state(), RoomState::Invited | RoomState::Knocked) {
                info.mark_as_joined();
                info.mark_state_partially_synced();
                // Our own member event changed, so the member list is read again.
                info.mark_members_missing();
                marked = true;
                (info, RoomInfoNotableUpdateReasons::MEMBERSHIP)
            } else {
                (info, RoomInfoNotableUpdateReasons::empty())
            }
        })
        .await;
    saved.is_ok() && marked
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::AnyStrippedStateEvent;
    use matrix_sdk::ruma::room_id;
    use matrix_sdk::ruma::serde::Raw;
    use matrix_sdk::sync::{InvitedRoomUpdate, JoinedRoomUpdate, KnockedRoomUpdate};

    use super::*;
    use crate::matrix::left::testing::{ME, Server};

    const ROOM: &str = "!late:localhost";

    fn invitation() -> Raw<AnyStrippedStateEvent> {
        let json = serde_json::json!({
            "type": "m.room.member",
            "state_key": ME,
            "sender": "@bob:localhost",
            "content": { "membership": "invite" }
        });
        Raw::from_json(serde_json::value::to_raw_value(&json).unwrap())
    }

    fn invited(fresh: bool) -> RoomUpdates {
        let mut room = InvitedRoomUpdate::default();
        if fresh {
            room.invite_state.events.push(invitation());
        }
        let mut updates = RoomUpdates::default();
        updates
            .invited
            .insert(room_id!("!late:localhost").to_owned(), room);
        updates
    }

    fn on_server(rooms: &[&RoomId]) -> HashSet<OwnedRoomId> {
        rooms.iter().map(|id| (*id).to_owned()).collect()
    }

    /// Waits up to five seconds for `room` to be in `state`.
    async fn in_state(room: &Room, state: RoomState) -> bool {
        for _ in 0..500 {
            if room.state() == state {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        room.state() == state
    }

    #[test]
    fn news_of_a_room_that_looks_invited_is_asked_about_at_once() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert_eq!(looks.next_due(), Some(now));
        assert!(looks.due(now));
        // Asked: nothing more is due until the answer comes.
        assert_eq!(looks.next_due(), None);
        assert!(!looks.due(now));
        let back = looks.answered(Some(&on_server(&[room_id!("!late:localhost")])), now);
        assert_eq!(back, vec![room_id!("!late:localhost").to_owned()]);
        assert!(looks.rooms.is_empty());
    }

    #[test]
    fn an_invitation_that_comes_while_the_question_is_on_its_way_is_asked_about_again() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        // A new invitation (as after leaving and being invited again): the answer may be
        // from before it, so it marks nothing joined, and the room is asked about anew.
        note(&mut looks, &invited(true), now);
        let back = looks.answered(Some(&on_server(&[room_id!("!late:localhost")])), now);
        assert!(back.is_empty());
        assert_eq!(looks.next_due(), Some(now));
        assert!(looks.due(now));
    }

    #[test]
    fn news_without_an_invitation_while_the_question_is_on_its_way_leaves_the_answer_good() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        // The SDK tells of the room it has as invited, with nothing new about the account.
        note(&mut looks, &invited(false), now);
        let back = looks.answered(Some(&on_server(&[room_id!("!late:localhost")])), now);
        assert_eq!(back, vec![room_id!("!late:localhost").to_owned()]);
    }

    #[test]
    fn a_room_the_server_does_not_list_is_asked_about_again_only_after_news_and_a_pause() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        assert!(looks.answered(Some(&on_server(&[])), now).is_empty());
        // A real invitation: no question without news.
        assert_eq!(looks.next_due(), None);
        note(&mut looks, &invited(false), now);
        assert_eq!(looks.next_due(), Some(now + Duration::from_secs(30)));
        assert!(!looks.due(now + Duration::from_secs(29)));
        assert!(looks.due(now + Duration::from_secs(30)));
        assert!(looks.answered(Some(&on_server(&[])), now).is_empty());
        note(&mut looks, &invited(false), now);
        assert_eq!(looks.next_due(), Some(now + Duration::from_secs(60)));
    }

    #[test]
    fn a_question_without_an_answer_is_put_again_after_a_pause() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        assert!(looks.answered(None, now).is_empty());
        assert_eq!(looks.next_due(), Some(now + Duration::from_secs(10)));
    }

    #[test]
    fn a_room_joined_or_left_in_a_sync_answer_is_not_asked_about() {
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        let mut joined = RoomUpdates::default();
        joined.joined.insert(
            room_id!("!late:localhost").to_owned(),
            JoinedRoomUpdate::default(),
        );
        note(&mut looks, &joined, now);
        assert_eq!(looks.next_due(), None);
        assert!(looks.rooms.is_empty());
    }

    #[test]
    fn a_knock_is_news_as_an_invitation_is() {
        let now = Instant::now();
        let mut looks = Looks::default();
        let mut knocked = RoomUpdates::default();
        knocked.knocked.insert(
            room_id!("!late:localhost").to_owned(),
            KnockedRoomUpdate::default(),
        );
        note(&mut looks, &knocked, now);
        assert!(looks.due(now));
    }

    #[test]
    fn the_rooms_remembered_are_bounded_and_settled_ones_make_room_first() {
        let now = Instant::now();
        let mut looks = Looks::default();
        let id = |n: usize| OwnedRoomId::try_from(format!("!r{n}:localhost")).unwrap();
        for n in 0..MOST {
            looks.seen(&id(n), true, now);
        }
        assert!(looks.due(now));
        // All asked, none listed: settled, and the first to go for new ones.
        assert!(looks.answered(Some(&HashSet::new()), now).is_empty());
        looks.seen(&id(MOST), true, now);
        assert_eq!(looks.rooms.len(), MOST);
        assert!(looks.rooms.contains_key(&id(MOST)));
        // With every one waiting for a question, a new one is not remembered.
        let mut waiting = Looks::default();
        for n in 0..MOST {
            waiting.seen(&id(n), true, now);
        }
        waiting.seen(&id(MOST), true, now);
        assert_eq!(waiting.rooms.len(), MOST);
        assert!(!waiting.rooms.contains_key(&id(MOST)));
    }

    /// The case seen against a real server: a room joined, then a late sync answer with
    /// the invitation from before the join.
    #[tokio::test]
    async fn a_joined_room_a_late_answer_shows_invited_is_joined_again_as_the_server_lists_it() {
        let client = Server {
            joined: vec![ROOM],
            invited_later: vec![ROOM],
            server_joined: vec![ROOM],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        assert_eq!(room.state(), RoomState::Joined);
        let mut answers = client.subscribe_to_all_room_updates();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
        ));
        client.sync_once(SyncSettings::default()).await.unwrap();
        // The late answer was taken in as an invitation (the SDK made the room look
        // invited); the server's list then put it right.
        let late = answers.recv().await.unwrap();
        assert!(late.invited.contains_key(room_id!("!late:localhost")));
        assert!(in_state(&room, RoomState::Joined).await);
        follower.abort();
    }

    #[tokio::test]
    async fn a_room_that_looks_invited_stays_so_when_the_server_does_not_list_it() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let client = Server {
            joined: vec![ROOM],
            invited_later: vec![ROOM],
            seen: seen.clone(),
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
        ));
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        let asked = || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("/joined_rooms"))
        };
        for _ in 0..500 {
            if asked() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(asked());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(room.state(), RoomState::Invited);
        follower.abort();
    }

    /// A room left looking invited by an earlier session (before this fix, or by a
    /// client elsewhere) is put right at the start.
    #[tokio::test]
    async fn a_room_stored_as_invited_that_the_server_lists_is_joined_again_at_the_start() {
        let client = Server {
            invited: vec![ROOM],
            server_joined: vec![ROOM],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
        ));
        assert!(in_state(&room, RoomState::Joined).await);
        follower.abort();
    }

    #[tokio::test]
    async fn only_a_room_that_looks_invited_or_knocked_is_marked_joined() {
        let client = Server {
            joined: vec![ROOM],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        assert!(!mark_joined(&room).await);
        room.update_and_save_room_info(|mut info| {
            info.mark_as_left();
            (info, RoomInfoNotableUpdateReasons::MEMBERSHIP)
        })
        .await
        .unwrap();
        assert!(!mark_joined(&room).await);
        assert_eq!(room.state(), RoomState::Left);
    }
}
