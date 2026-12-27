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
//!
//! The marking is a write to the store, so the session loop does it, on its queue of
//! sync operations, and never while the session is paused or fenced (a frozen browser
//! tab writes nothing). Its side is [`Hold`]. While it holds, no question is put, one on
//! its way is dropped, and what was answered before is not marked: once the session goes
//! on, the rooms that still look invited are asked about anew.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::sync::RoomUpdates;
use matrix_sdk::{BoxFuture, Client, Room, RoomState};
use matrix_sdk_base::RoomInfoNotableUpdateReasons;
use tokio::sync::broadcast::{
    self,
    error::{RecvError, TryRecvError},
};
use tokio::sync::{mpsc, watch};

use crate::time::Instant;

/// More rooms than this are not remembered at once. Those settled (asked about, and not
/// joined) make room for new ones first.
const MOST: usize = 500;

/// The pause after the `n`th answer in a row that the account is not in a room (from 1),
/// or after the `n + 1`th question in a row that got no answer at all. The pause grows, so
/// a real invitation with a lot of news costs few questions, and a server that does not
/// answer is asked less and less often, but at least every few minutes.
fn pause(n: u8) -> Duration {
    match n {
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
    /// The questions in a row about the room that got no answer.
    misses: u8,
    /// The room is in the question on its way.
    asked: bool,
    /// An invitation or a knock came while the question was on its way. The answer may
    /// tell of a time before it, so it says nothing about this room.
    newer: bool,
}

/// The rooms the server listed, on their way to the session loop to be marked joined. An
/// invitation or a knock that comes before the mark takes the room off, as the list may
/// be from before it; the room is then asked about anew. Shared with the marking, which
/// takes each room off as it comes to it.
#[derive(Clone, Default)]
struct Vouched(Arc<Mutex<HashSet<OwnedRoomId>>>);

impl Vouched {
    fn rooms(&self) -> MutexGuard<'_, HashSet<OwnedRoomId>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `room_id` could be added: never more than [`MOST`] at once.
    fn add(&self, room_id: &RoomId) -> bool {
        let mut rooms = self.rooms();
        if rooms.len() >= MOST && !rooms.contains(room_id) {
            return false;
        }
        rooms.insert(room_id.to_owned());
        true
    }

    /// Whether `room_id` was there; it is not afterwards.
    fn take(&self, room_id: &RoomId) -> bool {
        self.rooms().remove(room_id)
    }

    fn clear(&self) {
        self.rooms().clear();
    }
}

/// The rooms that look invited or knocked, and where each stands with the server.
#[derive(Default)]
struct Looks {
    rooms: HashMap<OwnedRoomId, Entry>,
    vouched: Vouched,
}

impl Looks {
    fn with(vouched: Vouched) -> Self {
        Self {
            rooms: HashMap::new(),
            vouched,
        }
    }

    /// News of a room that looks invited or knocked. `fresh` is set when the news came
    /// with an invitation or a knock (its stripped state), and not only as news of a room
    /// the SDK already has as invited.
    fn seen(&mut self, room_id: &RoomId, fresh: bool, now: Instant) {
        if fresh {
            self.vouched.take(room_id);
        }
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
                misses: 0,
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

    /// The question on its way was dropped: the rooms in it are to be asked about again,
    /// from `now`.
    fn withdrawn(&mut self, now: Instant) {
        for entry in self.rooms.values_mut().filter(|entry| entry.asked) {
            entry.asked = false;
            entry.newer = false;
            entry.wanted = true;
            entry.ask_at = now;
        }
    }

    /// Takes in the server's answer to the question: the rooms the account is in, or
    /// `None` if no answer came. Returns the rooms asked about that the server lists, so
    /// that they are joined again; they are vouched for until then.
    fn answered(
        &mut self,
        on_server: Option<&HashSet<OwnedRoomId>>,
        now: Instant,
    ) -> Vec<OwnedRoomId> {
        let mut back = Vec::new();
        let vouched = &self.vouched;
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
                Some(joined) if joined.contains(room_id) && vouched.add(room_id) => {
                    back.push(room_id.clone());
                    false
                }
                // Listed, but too many wait to be marked: asked about again later.
                Some(joined) if joined.contains(room_id) => {
                    entry.misses = 0;
                    entry.wanted = true;
                    entry.ask_at = now + pause(0);
                    true
                }
                Some(_) => {
                    entry.misses = 0;
                    entry.answers = entry.answers.saturating_add(1);
                    entry.ask_at = now + pause(entry.answers);
                    true
                }
                // No answer is not an answer: the room is asked about again after a pause,
                // longer with each question in a row that got none (a server out of reach
                // is not asked every few seconds for as long as it is).
                None => {
                    entry.misses = entry.misses.saturating_add(1);
                    entry.wanted = true;
                    entry.ask_at = now + pause(entry.misses.saturating_sub(1));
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

/// The rooms that look invited or knocked and that are not remembered, as news: those
/// handed over to be marked joined before a pause, which the pause left unmarked. (The
/// others stand as they did; a tab that is often put away and back asks no more for it.)
fn look_at_unknown(client: &Client, looks: &mut Looks, now: Instant) {
    for room in client.rooms() {
        if matches!(room.state(), RoomState::Invited | RoomState::Knocked)
            && !looks.rooms.contains_key(room.room_id())
        {
            looks.seen(room.room_id(), true, now);
        }
    }
}

/// Takes in one piece of news. Returns `false` once the sync answers end (the client is
/// gone).
fn take_news(
    client: &Client,
    looks: &mut Looks,
    news: Result<RoomUpdates, RecvError>,
    now: Instant,
) -> bool {
    match news {
        Ok(rooms) => note(looks, &rooms, now),
        // Answers were missed, and with them perhaps an invitation: every room that looks
        // invited or knocked is news.
        Err(RecvError::Lagged(_)) => look_at_all(client, looks, now),
        Err(RecvError::Closed) => return false,
    }
    true
}

/// Takes in the server's answer, after the news that came while it was on its way: an
/// invitation among that news makes the answer say nothing about its room. Returns the
/// rooms to mark joined again, or `None` once the sync answers end.
fn take_answer(
    client: &Client,
    looks: &mut Looks,
    updates: &mut broadcast::Receiver<RoomUpdates>,
    on_server: Option<&HashSet<OwnedRoomId>>,
    now: Instant,
) -> Option<Vec<OwnedRoomId>> {
    loop {
        let news = match updates.try_recv() {
            Ok(rooms) => Ok(rooms),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Lagged(missed)) => Err(RecvError::Lagged(missed)),
            Err(TryRecvError::Closed) => Err(RecvError::Closed),
        };
        if !take_news(client, looks, news, now) {
            return None;
        }
    }
    Some(looks.answered(on_server, now))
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

/// The session loop's side of the check (see the module's last words).
pub(super) struct Hold {
    held: watch::Sender<bool>,
    back: mpsc::UnboundedReceiver<Vec<OwnedRoomId>>,
    vouched: Vouched,
}

/// The check's side, for [`follow`]: a copy for each run of it.
#[derive(Clone)]
pub(super) struct Follower {
    held: watch::Receiver<bool>,
    back: mpsc::UnboundedSender<Vec<OwnedRoomId>>,
    vouched: Vouched,
}

/// The two sides, for a session that is not paused.
pub(super) fn hold() -> (Hold, Follower) {
    let (held, held_rx) = watch::channel(false);
    let (back_tx, back) = mpsc::unbounded_channel();
    let vouched = Vouched::default();
    (
        Hold {
            held,
            back,
            vouched: vouched.clone(),
        },
        Follower {
            held: held_rx,
            back: back_tx,
            vouched,
        },
    )
}

impl Hold {
    /// The session is paused or fenced: no question is put, and one on its way is dropped.
    pub(super) fn pause(&self) {
        self.held.send_replace(true);
    }

    /// The session goes on. What was answered before is dropped, not marked: the answer is
    /// old, and the session's queue of sync operations, where it would have been marked,
    /// was emptied. The rooms that still look invited are asked about anew.
    pub(super) fn resume(&mut self) {
        while self.back.try_recv().is_ok() {}
        self.vouched.clear();
        self.held.send_replace(false);
    }

    /// The next rooms to mark joined again, with [`Self::join_again`].
    pub(super) async fn due(&mut self) -> Option<Vec<OwnedRoomId>> {
        self.back.recv().await
    }

    /// The marking of `rooms` as joined again, for the session's queue of sync operations.
    pub(super) fn join_again(
        &self,
        client: Client,
        rooms: Vec<OwnedRoomId>,
    ) -> impl Future<Output = ()> + 'static {
        let vouched = self.vouched.clone();
        async move { join_again(&client, &vouched, &rooms).await }
    }
}

enum Turn {
    /// The session paused, or went on (`true`), or ended (`false`).
    Held(bool),
    News(Result<RoomUpdates, RecvError>),
    Answer(Option<HashSet<OwnedRoomId>>),
    Due,
}

/// For the whole session: follows the sync answers in `updates`, and hands the session
/// loop the rooms that look invited or knocked but that the server lists as joined.
/// `updates` is made before the sync starts, so that its first answers are not missed.
pub(super) async fn follow(
    client: Client,
    mut updates: broadcast::Receiver<RoomUpdates>,
    mut hold: Follower,
) {
    let mut looks = Looks::with(hold.vouched.clone());
    look_at_all(&client, &mut looks, Instant::now());
    let mut question: Option<Question> = None;
    loop {
        // No question while the session is paused or fenced.
        let held = *hold.held.borrow();
        // One question at a time, put after the news it is about has been taken in.
        if !held && question.is_none() && looks.due(Instant::now()) {
            question = Some(ask(&client));
        }
        let next = if held || question.is_some() {
            None
        } else {
            looks.next_due()
        };
        // A pause first: an answer that comes with it is not taken in.
        let turn = tokio::select! {
            biased;
            changed = hold.held.changed() => Turn::Held(changed.is_ok()),
            news = updates.recv() => Turn::News(news),
            joined = answer(&mut question) => Turn::Answer(joined),
            () = crate::rt::until(next) => Turn::Due,
        };
        match turn {
            Turn::Held(true) => {
                // Paused, or going on after a pause: the question on its way may be from
                // before it, and is dropped (unanswered, its request with it).
                question = None;
                let now = Instant::now();
                looks.withdrawn(now);
                if !*hold.held.borrow() {
                    look_at_unknown(&client, &mut looks, now);
                }
            }
            Turn::Held(false) => return,
            Turn::News(news) => {
                if !take_news(&client, &mut looks, news, Instant::now()) {
                    return;
                }
            }
            Turn::Answer(joined) => {
                question = None;
                let Some(back) = take_answer(
                    &client,
                    &mut looks,
                    &mut updates,
                    joined.as_ref(),
                    Instant::now(),
                ) else {
                    return;
                };
                if !back.is_empty() && hold.back.send(back).is_err() {
                    return;
                }
            }
            Turn::Due => {}
        }
    }
}

async fn join_again(client: &Client, vouched: &Vouched, rooms: &[OwnedRoomId]) {
    let mut marked = 0usize;
    for room_id in rooms {
        match client.get_room(room_id) {
            Some(room) => {
                if mark_joined(&room, vouched).await {
                    marked += 1;
                }
            }
            None => {
                vouched.take(room_id);
            }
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
/// if it still looks invited or knocked and is still vouched for. This is done under the
/// store's lock, so no sync answer is worked in meanwhile. Returns whether the room was
/// marked.
async fn mark_joined(room: &Room, vouched: &Vouched) -> bool {
    if !matches!(room.state(), RoomState::Invited | RoomState::Knocked) {
        vouched.take(room.room_id());
        return false;
    }
    // An invitation came since the list was asked for: nothing to write.
    if !vouched.rooms().contains(room.room_id()) {
        return false;
    }
    let mut marked = false;
    let saved = room
        .update_and_save_room_info(|mut info| {
            if vouched.take(info.room_id())
                && matches!(info.state(), RoomState::Invited | RoomState::Knocked)
            {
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
    use crate::rt;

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

    /// Waits up to five seconds for rooms to mark joined again, and marks them, as the
    /// session loop does.
    async fn mark_what_comes_back(hold: &mut Hold, client: &Client) -> Vec<OwnedRoomId> {
        let rooms = tokio::time::timeout(Duration::from_secs(5), hold.due())
            .await
            .expect("rooms to mark joined again")
            .expect("the check runs");
        hold.join_again(client.clone(), rooms.clone()).await;
        rooms
    }

    /// Waits up to five seconds for the server to be asked for its list.
    async fn asked(seen: &Mutex<Vec<String>>) -> bool {
        let asked = || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("/joined_rooms"))
        };
        for _ in 0..500 {
            if asked() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        asked()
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

    /// A server out of reach is not asked every ten seconds for as long as it is.
    #[test]
    fn questions_that_get_no_answer_are_put_less_and_less_often_until_one_is_answered() {
        let mut now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        let mut pauses = Vec::new();
        for _ in 0..5 {
            assert!(looks.due(now));
            assert!(looks.answered(None, now).is_empty());
            let next = looks.next_due().expect("asked again");
            pauses.push(next - now);
            now = next;
        }
        let secs = Duration::from_secs;
        assert_eq!(pauses, [secs(10), secs(30), secs(60), secs(300), secs(300)]);
        // An answer ends the row: the next question that gets none waits ten seconds again.
        assert!(looks.due(now));
        assert!(looks.answered(Some(&on_server(&[])), now).is_empty());
        note(&mut looks, &invited(false), now);
        now = looks.next_due().expect("asked again after news");
        assert!(looks.due(now));
        assert!(looks.answered(None, now).is_empty());
        assert_eq!(looks.next_due(), Some(now + secs(10)));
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
        let (mut hold, side) = hold();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        client.sync_once(SyncSettings::default()).await.unwrap();
        // The late answer was taken in as an invitation (the SDK made the room look
        // invited); the server's list then put it right.
        let late = answers.recv().await.unwrap();
        assert!(late.invited.contains_key(room_id!("!late:localhost")));
        assert_eq!(
            mark_what_comes_back(&mut hold, &client).await,
            [room_id!("!late:localhost").to_owned()]
        );
        assert_eq!(room.state(), RoomState::Joined);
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
        let (mut hold, side) = hold();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        client.sync_once(SyncSettings::default()).await.unwrap();
        assert_eq!(room.state(), RoomState::Invited);
        assert!(asked(&seen).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(hold.back.try_recv().is_err());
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
        let (mut hold, side) = hold();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        mark_what_comes_back(&mut hold, &client).await;
        assert_eq!(room.state(), RoomState::Joined);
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
        let vouched = Vouched::default();
        assert!(vouched.add(room.room_id()));
        assert!(!mark_joined(&room, &vouched).await);
        room.update_and_save_room_info(|mut info| {
            info.mark_as_left();
            (info, RoomInfoNotableUpdateReasons::MEMBERSHIP)
        })
        .await
        .unwrap();
        assert!(vouched.add(room.room_id()));
        assert!(!mark_joined(&room, &vouched).await);
        assert_eq!(room.state(), RoomState::Left);
        assert!(vouched.rooms().is_empty());
    }

    /// The marking waits on the session loop's queue: an invitation that comes meanwhile
    /// (after leaving, say) may be newer than the server's list, so the room stays
    /// invited, and is asked about anew.
    #[tokio::test]
    async fn a_room_invited_again_before_it_is_marked_joined_stays_invited_and_is_asked_about_anew()
    {
        let client = Server {
            invited: vec![ROOM],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        let back = looks.answered(Some(&on_server(&[room_id!("!late:localhost")])), now);
        assert_eq!(back, [room_id!("!late:localhost").to_owned()]);
        note(&mut looks, &invited(true), now);
        join_again(&client, &looks.vouched, &back).await;
        assert_eq!(room.state(), RoomState::Invited);
        assert!(looks.due(now));
    }

    /// A late answer and the news that came while it was on its way can be ready at once:
    /// the news is taken in first.
    #[tokio::test]
    async fn an_invitation_that_came_with_the_answer_is_taken_in_before_it() {
        let client = Server::default().client().await;
        let (news, mut updates) = broadcast::channel(8);
        let now = Instant::now();
        let mut looks = Looks::default();
        note(&mut looks, &invited(true), now);
        assert!(looks.due(now));
        news.send(invited(true)).unwrap();
        let back = take_answer(
            &client,
            &mut looks,
            &mut updates,
            Some(&on_server(&[room_id!("!late:localhost")])),
            now,
        );
        assert_eq!(back, Some(Vec::new()));
        assert!(looks.due(now));
        assert!(looks.vouched.rooms().is_empty());
    }

    /// A frozen browser tab puts no question to the server, and its rooms are asked about
    /// once it goes on.
    #[tokio::test]
    async fn no_question_is_put_while_the_session_is_held_and_the_rooms_are_asked_about_once_it_goes_on()
     {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let client = Server {
            invited: vec![ROOM],
            server_joined: vec![ROOM],
            seen: seen.clone(),
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let (mut hold, side) = hold();
        hold.pause();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.ends_with("/joined_rooms"))
        );
        assert!(hold.back.try_recv().is_err());
        assert_eq!(room.state(), RoomState::Invited);
        hold.resume();
        mark_what_comes_back(&mut hold, &client).await;
        assert_eq!(room.state(), RoomState::Joined);
        follower.abort();
    }

    #[tokio::test]
    async fn an_answer_on_its_way_when_the_session_is_held_is_dropped_and_the_room_asked_about_anew()
     {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let client = Server {
            invited: vec![ROOM],
            server_joined: vec![ROOM],
            seen: seen.clone(),
            joined_rooms_gate: Some(gate.clone()),
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let (mut hold, side) = hold();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        // The question waits at the server; the session is held; then the answer comes.
        assert!(asked(&seen).await);
        hold.pause();
        tokio::time::sleep(Duration::from_millis(100)).await;
        gate.add_permits(1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(hold.back.try_recv().is_err());
        assert_eq!(room.state(), RoomState::Invited);
        gate.add_permits(10);
        hold.resume();
        mark_what_comes_back(&mut hold, &client).await;
        assert_eq!(room.state(), RoomState::Joined);
        follower.abort();
    }

    #[tokio::test]
    async fn a_room_whose_marking_a_pause_left_undone_is_asked_about_again_once_the_session_goes_on()
     {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let client = Server {
            invited: vec![ROOM],
            server_joined: vec![ROOM],
            seen: seen.clone(),
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let (mut hold, side) = hold();
        let follower = rt::spawn(follow(
            client.clone(),
            client.subscribe_to_all_room_updates(),
            side,
        ));
        // Handed over, and then the session pauses before the loop marks it.
        tokio::time::timeout(Duration::from_secs(5), hold.due())
            .await
            .expect("handed over")
            .expect("the check runs");
        hold.pause();
        hold.resume();
        mark_what_comes_back(&mut hold, &client).await;
        assert_eq!(room.state(), RoomState::Joined);
        follower.abort();
    }

    /// Rooms handed over before a pause wait on a queue that the pause empties; once the
    /// session goes on, their old answer marks nothing.
    #[tokio::test]
    async fn rooms_answered_before_the_session_was_held_are_not_marked_joined_after_it() {
        let client = Server {
            invited: vec![ROOM],
            ..Server::default()
        }
        .client()
        .await;
        let room = client.get_room(room_id!("!late:localhost")).unwrap();
        let (mut hold, side) = hold();
        assert!(side.vouched.add(room.room_id()));
        side.back.send(vec![room.room_id().to_owned()]).unwrap();
        hold.pause();
        hold.resume();
        assert!(hold.back.try_recv().is_err());
        hold.join_again(client.clone(), vec![room.room_id().to_owned()])
            .await;
        assert_eq!(room.state(), RoomState::Invited);
    }
}
