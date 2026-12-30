//! Rooms the user left in this session, so that they stay gone.
//!
//! Leaving and forgetting a room removes it here at once. A sync answer that was on its
//! way (or a server that mentions the room once more) can put it back, and since it
//! then comes without a membership, it comes back as a room the user is in: a room
//! that no later news corrects, because for the server there is nothing to tell.
//! Seen against a real server: a room left 30 seconds before, still listed, while a
//! fresh sync no longer knew it.
//!
//! So a room that was left is kept out of the list until something says otherwise:
//! the user joins it again here, an invitation or a knock for it arrives, or the
//! server says that the account is in it (joined again from another client). The server
//! is asked a while after leaving, and again, less and less often, for as long as the
//! room goes on looking joined.
//!
//! The list is not the only thing that would see such a room: whatever in the worker
//! wants the rooms the account is in leaves out those that are [gone](LeftRooms::gone)
//! (or, where only an id is at hand, [left](LeftRooms::is_left)).
//!
//! The store keeps such a room as it came back, and this list lasts only a session:
//! after a restart the room would look like any other. So, once a session, the rooms
//! the store had as joined at the start are checked against the server's list (see
//! [`StartCheck`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::Shared;
use matrix_sdk::ruma::api::client::membership::joined_rooms;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use matrix_sdk::{BoxFuture, Client, Room, RoomState};
use tokio::sync::Notify;

use crate::rt::{self, JoinHandle, JoinSet};
use crate::time::Instant;

/// A room that shows up as joined this long after it was left is asked about.
const ASK_AFTER: Duration = Duration::from_secs(10);
/// More rooms than this are not remembered: the oldest go.
const MOST: usize = 500;

/// How long to wait before asking about a room that goes on looking joined, after
/// `answers` answers that the account is not in it: less and less often, but never
/// less often than every few minutes, so that joining again elsewhere shows.
fn pause(answers: u8) -> Duration {
    match answers {
        0 => ASK_AFTER,
        1 => Duration::from_secs(30),
        2 => Duration::from_secs(60),
        _ => Duration::from_secs(5 * 60),
    }
}

struct Entry {
    /// When the room was left. Leaving it again starts a new entry, which an answer to
    /// a question about the old one says nothing about.
    since: Instant,
    /// When the server may be asked (again) whether the account is in it.
    ask_at: Instant,
    /// The answers so far that it is not, which make the pause grow.
    answers: u8,
    /// A question is on its way.
    asking: bool,
    /// The room list shows it as joined: the list is to be looked at again at `ask_at`.
    waiting: bool,
}

#[derive(Clone, Default)]
pub struct LeftRooms {
    rooms: Arc<Mutex<HashMap<OwnedRoomId, Entry>>>,
    /// The room list (and the spaces) are to be made again: a room turned out to be
    /// joined after all, an invitation or a knock for one came, or an answer changed
    /// when to ask next.
    wake: Arc<Notify>,
    /// The question on its way, and when it was put: rooms that fall due together (as
    /// all those found at the start do) cost one request, not one each.
    question: Arc<Mutex<Option<(Instant, Question)>>>,
    /// Those waiting for an answer to it (see [`Self::hides`]). They hold the session's
    /// client: given up with the session (see [`Self::stop`]).
    askers: Arc<Mutex<JoinSet<()>>>,
}

/// A question to the server about the rooms the account is in, shared by the rooms
/// asked about while it is on its way. (matrix-sdk's `BoxFuture` is `Send` only outside
/// the browser, where the client's requests are not.)
type Question = Shared<BoxFuture<'static, Option<Arc<HashSet<OwnedRoomId>>>>>;

impl std::fmt::Debug for LeftRooms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.rooms.lock().map_or(0, |rooms| rooms.len());
        write!(f, "LeftRooms({count})")
    }
}

/// What the room list does with a room (see [`LeftRooms::hides`]).
#[derive(Debug, PartialEq, Eq)]
enum Look {
    Show,
    Hide,
    /// Hides it, and asks the server about it (left at this time).
    Ask(Instant),
}

impl LeftRooms {
    /// The user left this room.
    pub fn mark(&self, room_id: &RoomId) {
        self.mark_at(room_id, Instant::now());
    }

    fn mark_at(&self, room_id: &RoomId, now: Instant) {
        let Ok(mut rooms) = self.rooms.lock() else {
            return;
        };
        remember(&mut rooms, room_id, now, 0);
    }

    /// Rooms that look joined though the server, asked at the start of the session,
    /// does not list them: remembered as left at `now`. That answer counts as the first,
    /// so the next question waits as long as after one. A room remembered already (left
    /// here meanwhile) stays as it is.
    fn mark_not_in(&self, room_ids: &[OwnedRoomId], now: Instant) {
        let Ok(mut rooms) = self.rooms.lock() else {
            return;
        };
        for room_id in room_ids.iter().take(MOST) {
            if !rooms.contains_key(room_id) {
                remember(&mut rooms, room_id, now, 1);
            }
        }
    }

    /// The user is joining this room (again): it is a room like any other.
    pub fn clear(&self, room_id: &RoomId) {
        let removed = self
            .rooms
            .lock()
            .is_ok_and(|mut rooms| rooms.remove(room_id).is_some());
        // The list may have been made while the join was on its way, without the room.
        if removed {
            self.wake.notify_one();
        }
    }

    /// Whether the room was left and nothing has said otherwise. Where the room itself
    /// is at hand, [`Self::gone`] knows better.
    pub fn is_left(&self, room_id: &RoomId) -> bool {
        self.rooms
            .lock()
            .is_ok_and(|rooms| rooms.contains_key(room_id))
    }

    /// Whether `room` was left in this session and nothing has said otherwise since: it
    /// may look joined (a sync answer that was on its way brings it back that way), but
    /// the account is not in it. An invitation or a knock since is news, so such a room
    /// is not gone.
    pub fn gone(&self, room: &Room) -> bool {
        self.gone_as(room.room_id(), room.state())
    }

    pub(super) fn gone_as(&self, room_id: &RoomId, state: RoomState) -> bool {
        !matches!(state, RoomState::Invited | RoomState::Knocked) && self.is_left(room_id)
    }

    /// For the room list: whether `room` is kept out of it (it is [gone](Self::gone)).
    /// An invitation or a knock is news and ends the remembering; a room that looks
    /// joined is asked about, and asked again for as long as it goes on looking so.
    pub fn hides(&self, room: &Room) -> bool {
        match self.look(room.room_id(), room.state(), Instant::now()) {
            Look::Show => false,
            Look::Hide => true,
            Look::Ask(since) => {
                let question = self.question(&room.client(), since);
                let (room_id, left) = (room.room_id().to_owned(), self.clone());
                let mut askers = self.askers.lock().unwrap_or_else(PoisonError::into_inner);
                while askers.try_join_next().is_some() {}
                askers.spawn(async move {
                    let joined = question.await.map(|rooms| rooms.contains(&room_id));
                    left.answered(&room_id, since, joined, Instant::now());
                    // Back in the list, or a new time to ask: either way the list is to
                    // be looked at again.
                    left.wake.notify_one();
                });
                true
            }
        }
    }

    /// At the end of the session: the questions on their way, and those waiting for
    /// them, are given up. (Rooms are not asked about after it.)
    pub fn stop(&self) {
        self.askers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .abort_all();
        *self.question.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The question on its way, if it was put after the room was left at `since` (one
    /// put before could tell of the time the account was still in it); else a new one.
    fn question(&self, client: &Client, since: Instant) -> Question {
        let ask = || {
            let client = client.clone();
            let question: BoxFuture<'static, _> =
                Box::pin(async move { server_joined(&client).await.map(Arc::new) });
            question.shared()
        };
        let Ok(mut on_its_way) = self.question.lock() else {
            return ask();
        };
        if let Some((put, question)) = on_its_way.as_ref()
            && *put >= since
            && question.peek().is_none()
        {
            return question.clone();
        }
        // Put now: it is sent (by whoever waits for it first) no earlier than this.
        let question = ask();
        *on_its_way = Some((Instant::now(), question.clone()));
        question
    }

    fn look(&self, room_id: &RoomId, state: RoomState, now: Instant) -> Look {
        let Ok(mut rooms) = self.rooms.lock() else {
            return Look::Show;
        };
        let Some(entry) = rooms.get_mut(room_id) else {
            return Look::Show;
        };
        match state {
            // News: shown again. That includes an invitation that was declined here and
            // that a late answer brings back as one: invitations carry no time, so it
            // cannot be told from a new one, and hiding a real one would be worse than
            // showing a stale one, which is declined once more.
            RoomState::Invited | RoomState::Knocked => {
                rooms.remove(room_id);
                drop(rooms);
                // The spaces leave out a room that was left: they are to be made again
                // too, which the list's wake-up does.
                self.wake.notify_one();
                Look::Show
            }
            RoomState::Left | RoomState::Banned => {
                entry.waiting = false;
                Look::Hide
            }
            RoomState::Joined if entry.asking => Look::Hide,
            RoomState::Joined if now >= entry.ask_at => {
                entry.asking = true;
                entry.waiting = false;
                Look::Ask(entry.since)
            }
            RoomState::Joined => {
                entry.waiting = true;
                Look::Hide
            }
        }
    }

    /// Takes the server's answer about a room asked about because it looked joined after
    /// it was left at `since` (`None`: no answer came). Whether it is back.
    fn answered(
        &self,
        room_id: &RoomId,
        since: Instant,
        joined: Option<bool>,
        now: Instant,
    ) -> bool {
        let Ok(mut rooms) = self.rooms.lock() else {
            return false;
        };
        let Some(entry) = rooms.get_mut(room_id) else {
            return false;
        };
        // Joined and left again while the question was on its way: the answer can tell of
        // the time in between, and must not undo the newer leaving.
        if entry.since != since {
            return false;
        }
        entry.asking = false;
        match joined {
            Some(true) => {
                rooms.remove(room_id);
                true
            }
            Some(false) => {
                entry.answers = entry.answers.saturating_add(1);
                entry.ask_at = now + pause(entry.answers);
                false
            }
            // No answer is not an answer: asked again after the same pause.
            None => {
                entry.ask_at = now + pause(entry.answers);
                false
            }
        }
    }

    /// When the list is next to be looked at, to ask about a room that it shows joined.
    fn next_ask(&self) -> Option<Instant> {
        let rooms = self.rooms.lock().ok()?;
        rooms
            .values()
            .filter(|entry| entry.waiting && !entry.asking)
            .map(|entry| entry.ask_at)
            .min()
    }

    /// The time to ask came: the list is looked at again, and the rooms it still shows
    /// joined are asked about then. One no longer in it is not woken for again.
    fn woke(&self, now: Instant) {
        if let Ok(mut rooms) = self.rooms.lock() {
            for entry in rooms.values_mut().filter(|entry| entry.ask_at <= now) {
                entry.waiting = false;
            }
        }
    }

    /// Resolves when the room list is to be made again: a room kept out of it turned out
    /// to be joined, an invitation or a knock for one came, an answer changed when to
    /// ask next, or it is time to ask about one (which is done while the list is made).
    /// The rooms themselves may not change meanwhile, and then nothing else would make
    /// the list (or the spaces) again.
    pub async fn due(&self) {
        let next = self.next_ask();
        tokio::select! {
            () = self.wake.notified() => {}
            () = rt::until(next) => self.woke(Instant::now()),
        }
    }
}

/// Into `rooms`: `room_id`, left at `now`, after `answers` answers that the account is
/// not in it.
fn remember(rooms: &mut HashMap<OwnedRoomId, Entry>, room_id: &RoomId, now: Instant, answers: u8) {
    // Full: the oldest goes, unless the room is one of them already.
    if rooms.len() >= MOST
        && !rooms.contains_key(room_id)
        && let Some(oldest) = rooms
            .iter()
            .min_by_key(|(_, entry)| entry.since)
            .map(|(id, _)| id.clone())
    {
        rooms.remove(&oldest);
    }
    rooms.insert(
        room_id.to_owned(),
        Entry {
            since: now,
            ask_at: now + pause(answers),
            answers,
            asking: false,
            waiting: false,
        },
    );
}

/// The rooms the server says the account is in; `None` if it could not be asked.
pub(super) async fn server_joined(client: &Client) -> Option<HashSet<OwnedRoomId>> {
    let request = joined_rooms::v3::Request::new();
    let answer = rt::timeout(Duration::from_secs(20), client.send(request))
        .await
        .ok()?
        .ok()?;
    Some(answer.joined_rooms.into_iter().collect())
}

/// The check of the rooms the store has as joined, once a session.
///
/// A room left (and forgotten) in an earlier session, and brought back by a late answer
/// then, was written to the store looking joined, and looks so at every start since:
/// nothing on the server says otherwise, as the account has nothing more to do with it.
/// Only the server's list of the rooms the account is in tells. So the rooms the store
/// has as joined are taken before the sync starts, and once the first sync has been
/// worked in, a room among them that still looks joined and that the server does not
/// list is remembered as left, as if left here.
pub struct StartCheck {
    /// Until the check starts.
    at_start: Option<HashSet<OwnedRoomId>>,
    task: Option<JoinHandle<()>>,
}

impl StartCheck {
    /// Before the sync starts: what it brings is not looked at (the server's list could
    /// be older than a room joined meanwhile).
    pub fn new(client: &Client) -> Self {
        let at_start = client
            .joined_rooms()
            .iter()
            .map(|room| room.room_id().to_owned())
            .collect();
        Self {
            at_start: Some(at_start),
            task: None,
        }
    }

    /// The first sync has been worked in: the server is asked, in the background. Only
    /// the first call does anything.
    pub fn caught_up(&mut self, client: &Client, left: &LeftRooms) {
        if let Some(at_start) = self.at_start.take() {
            self.task = Some(rt::spawn(check_at_start(
                client.clone(),
                left.clone(),
                at_start,
            )));
        }
    }
}

/// Not beyond the session.
impl Drop for StartCheck {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// One request, whatever the number of rooms. Without an answer (offline, too slow,
/// refused) nothing is done, and the server is not asked again: the rooms stay as they
/// look, as before there was this check.
async fn check_at_start(client: Client, left: LeftRooms, at_start: HashSet<OwnedRoomId>) {
    if at_start.is_empty() {
        return;
    }
    let Some(on_server) = server_joined(&client).await else {
        return;
    };
    let joined_now = client.joined_rooms();
    let not_in = not_in_after_all(
        &at_start,
        joined_now.iter().map(|room| room.room_id()),
        &on_server,
    );
    if not_in.is_empty() {
        return;
    }
    tracing::info!(
        rooms = not_in.len(),
        "rooms the server says the account is not in are kept out"
    );
    // (One left and joined again here in the moment since the answer is kept out only
    // until it is asked about again, as any room that looks joined.)
    left.mark_not_in(&not_in, Instant::now());
    // Out of the room list, and out of the spaces.
    left.wake.notify_one();
}

/// Of the rooms that look joined now (`joined_now`), those that already did at the
/// start (`at_start`) and that the server does not list (`on_server`). One joined
/// since the start is left alone, whatever the server says: its list may be older.
fn not_in_after_all<'a>(
    at_start: &HashSet<OwnedRoomId>,
    joined_now: impl IntoIterator<Item = &'a RoomId>,
    on_server: &HashSet<OwnedRoomId>,
) -> Vec<OwnedRoomId> {
    joined_now
        .into_iter()
        .filter(|id| at_start.contains(*id) && !on_server.contains(*id))
        .map(ToOwned::to_owned)
        .collect()
}

/// Why there is no room to work with. Whoever tells the user has words of its own for it, that
/// say what was wanted of the room; those here are for where nothing more is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoRoom {
    NotAnId,
    Unknown,
    NotIn,
}

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAnId => "invalid room id",
            Self::Unknown => "this room is not known",
            Self::NotIn => "the account is not in this room",
        })
    }
}

impl std::error::Error for NoRoom {}

/// The room with this id, whatever the account is to it.
pub(super) fn known_room(client: &Client, room_id: &str) -> Result<Room, NoRoom> {
    let id = RoomId::parse(room_id).map_err(|_| NoRoom::NotAnId)?;
    client.get_room(&id).ok_or(NoRoom::Unknown)
}

/// The room with this id, if the account is in it (and has not left it in this
/// session, whatever a late sync answer makes it look like).
pub(super) fn room_here(client: &Client, left: &LeftRooms, room_id: &str) -> Result<Room, NoRoom> {
    let room = known_room(client, room_id)?;
    if room.state() != RoomState::Joined || left.gone(&room) {
        return Err(NoRoom::NotIn);
    }
    Ok(room)
}

/// [`room_here`], for whoever has no words of its own for why there is none.
pub(super) fn joined_room(
    client: &Client,
    left: &LeftRooms,
    room_id: &str,
) -> anyhow::Result<Room> {
    Ok(room_here(client, left, room_id)?)
}

/// A stand-in homeserver, for tests of what the worker does with the rooms it knows:
/// a client that has had one sync answer from it knows the rooms in that answer, and
/// what it asks later is answered from the same few things.
#[cfg(test)]
pub(super) mod testing {
    use std::sync::{Arc, Mutex};

    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::{AuthSession, Client, SessionMeta, SessionTokens};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The account the client is logged in as.
    pub const ME: &str = "@alice:localhost";
    /// The one other person in the rooms.
    pub const BOB: &str = "@bob:localhost";
    /// Bob's picture.
    pub const BOB_PICTURE: &str = "mxc://localhost/bob";

    #[derive(Default)]
    pub struct Server {
        /// Rooms the account is in, with Bob.
        pub joined: Vec<&'static str>,
        /// Rooms the account is in whose members did not come along (as some servers
        /// do it).
        pub without_members: Vec<&'static str>,
        /// Rooms Bob invited the account to, each as a chat with him.
        pub invited: Vec<&'static str>,
        /// Rooms that every sync answer after the first brings as invitations instead, as a
        /// late answer does: for a room in `joined`, the same room then looks invited.
        pub invited_later: Vec<&'static str>,
        /// The sync answers given so far.
        pub syncs: std::sync::atomic::AtomicUsize,
        /// Rooms the account data names as the chat with Bob.
        pub direct: Vec<&'static str>,
        /// What `/joined_rooms` lists.
        pub server_joined: Vec<&'static str>,
        /// If set, each `/joined_rooms` is answered only once it has taken a permit from
        /// here: a question held on its way.
        pub joined_rooms_gate: Option<Arc<tokio::sync::Semaphore>>,
        /// What a request for a single event gets.
        pub event: Option<Value>,
        /// Hold MSC3575/MSC4186 sliding-sync requests open until the client closes the
        /// connection so a real `SyncService` stays genuinely `State::Running`.
        pub hold_sliding_sync: bool,
        /// The paths asked for, in order.
        pub seen: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        /// A client of this server (logged in as [`ME`]) after its first sync.
        pub async fn client(self) -> Client {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = Arc::new(self);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(server.clone().answer(stream));
                }
            });
            let client = Client::builder()
                .homeserver_url(format!("http://{address}"))
                .build()
                .await
                .unwrap();
            let session = MatrixSession {
                meta: SessionMeta {
                    user_id: ME.try_into().unwrap(),
                    device_id: "STANDIN".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            };
            client
                .restore_session(AuthSession::Matrix(session))
                .await
                .unwrap();
            client.sync_once(SyncSettings::default()).await.unwrap();
            client
        }

        async fn answer(self: Arc<Self>, mut stream: tokio::net::TcpStream) {
            // The whole request is read (the head, and the body it announces), so that
            // closing the connection does not cut the answer off.
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            let head_end = loop {
                let Ok(read) = stream.read(&mut buffer).await else {
                    return;
                };
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..read]);
                if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < head_end + length {
                match stream.read(&mut buffer).await {
                    Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                    _ => break,
                }
            }
            let path = head.split_whitespace().nth(1).unwrap_or("/");
            let path = path.split('?').next().unwrap_or(path);
            if let Ok(mut seen) = self.seen.lock() {
                seen.push(path.to_owned());
            }
            if self.hold_sliding_sync && path.ends_with("/sync") && path.contains("msc3575") {
                // Keep the long-poll open until the client drops the connection.
                let mut sink = [0u8; 64];
                while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
                return;
            }
            if path.ends_with("/joined_rooms")
                && let Some(gate) = &self.joined_rooms_gate
            {
                let Ok(permit) = gate.acquire().await else {
                    return;
                };
                permit.forget();
            }
            let body = self.body_for(path).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }

        fn body_for(&self, path: &str) -> Value {
            if path == "/_matrix/client/versions" {
                json!({ "versions": ["v1.11"] })
            } else if path.ends_with("/sync") {
                self.sync()
            } else if path.ends_with("/joined_rooms") {
                json!({ "joined_rooms": self.server_joined })
            } else if path.contains("/event/") {
                self.event.clone().unwrap_or_else(|| json!({}))
            } else if let Some(target) = path.split("/join/").nth(1).or_else(|| {
                path.split("/rooms/")
                    .nth(1)
                    .and_then(|rest| rest.strip_suffix("/join"))
            }) {
                // Any room can be joined (by its address, or as a room by its id).
                json!({ "room_id": target.replace("%21", "!").replace("%3A", ":") })
            } else {
                json!({})
            }
        }

        fn sync(&self) -> Value {
            let count = self
                .syncs
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let later = count > 0;
            // The SDK skips an answer whose token it has had already: a late answer comes
            // with a token of its own. (Without one, every answer is the first again.)
            let next_batch = if later && !self.invited_later.is_empty() {
                format!("s{}", count + 1)
            } else {
                "s1".to_owned()
            };
            let joined: serde_json::Map<String, Value> = self
                .joined
                .iter()
                .filter(|room| !(later && self.invited_later.contains(*room)))
                .map(|room| (room.to_string(), joined_room(room, true)))
                .chain(
                    self.without_members
                        .iter()
                        .map(|room| (room.to_string(), joined_room(room, false))),
                )
                .collect();
            let invited: serde_json::Map<String, Value> = self
                .invited
                .iter()
                .chain(self.invited_later.iter().filter(|_| later))
                .map(|room| (room.to_string(), invited_room()))
                .collect();
            json!({
                "next_batch": next_batch,
                "rooms": { "join": joined, "invite": invited },
                "account_data": {
                    "events": [{ "type": "m.direct", "content": { BOB: self.direct } }]
                }
            })
        }
    }

    fn member(room: &str, user: &str, picture: Option<&str>) -> Value {
        let name = user
            .trim_start_matches('@')
            .split(':')
            .next()
            .unwrap_or(user);
        let mut content = json!({ "membership": "join", "displayname": name });
        if let Some(picture) = picture {
            content["avatar_url"] = json!(picture);
        }
        json!({
            "type": "m.room.member",
            "state_key": user,
            "sender": user,
            "event_id": format!("$member-{name}-{}", room.trim_start_matches('!')),
            "origin_server_ts": 1_000,
            "content": content
        })
    }

    fn joined_room(room: &str, members: bool) -> Value {
        let mut state = vec![json!({
            "type": "m.room.create",
            "state_key": "",
            "sender": ME,
            "event_id": format!("$create-{}", room.trim_start_matches('!')),
            "origin_server_ts": 500,
            "content": { "creator": ME, "room_version": "10" }
        })];
        if members {
            state.push(member(room, ME, None));
            state.push(member(room, BOB, Some(BOB_PICTURE)));
        }
        json!({
            "state": { "events": state },
            "timeline": { "events": [], "limited": false },
            "summary": { "m.joined_member_count": 2, "m.heroes": [BOB] }
        })
    }

    fn invited_room() -> Value {
        json!({
            "invite_state": { "events": [
                {
                    "type": "m.room.member",
                    "state_key": ME,
                    "sender": BOB,
                    "content": { "membership": "invite", "is_direct": true }
                },
                {
                    "type": "m.room.member",
                    "state_key": BOB,
                    "sender": BOB,
                    "content": { "membership": "join" }
                }
            ] }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::room_id;

    #[test]
    fn a_left_room_is_remembered_until_it_is_joined_again() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        assert!(!left.is_left(room));
        left.mark(room);
        assert!(left.is_left(room));
        assert!(!left.is_left(room_id!("!other:example.org")));
        left.clear(room);
        assert!(!left.is_left(room));
        // Nothing of a room is in the debug output.
        left.mark(room);
        assert_eq!(format!("{left:?}"), "LeftRooms(1)");
    }

    #[tokio::test]
    async fn joining_a_room_left_here_again_makes_the_list_again() {
        let left = LeftRooms::default();
        let room = room_id!("!back:example.org");
        left.clear(room);
        let woken = tokio::time::timeout(Duration::from_millis(50), left.due()).await;
        assert!(woken.is_err(), "nothing to make the list again for");
        left.mark(room);
        left.clear(room);
        tokio::time::timeout(Duration::from_secs(5), left.due())
            .await
            .expect("the list is made again with the room in it");
    }

    #[test]
    fn only_so_many_are_remembered() {
        let left = LeftRooms::default();
        for n in 0..MOST + 20 {
            let id = OwnedRoomId::try_from(format!("!r{n}:example.org")).unwrap();
            left.mark(&id);
        }
        assert_eq!(left.rooms.lock().unwrap().len(), MOST);
        // The newest are the ones kept.
        let newest = OwnedRoomId::try_from(format!("!r{}:example.org", MOST + 19)).unwrap();
        assert!(left.is_left(&newest));
    }

    #[test]
    fn leaving_a_remembered_room_again_does_not_push_another_out() {
        let left = LeftRooms::default();
        let start = Instant::now();
        let ids: Vec<OwnedRoomId> = (0..MOST)
            .map(|n| OwnedRoomId::try_from(format!("!r{n}:example.org")).unwrap())
            .collect();
        for (n, id) in ids.iter().enumerate() {
            left.mark_at(id, start + Duration::from_millis(n as u64));
        }
        left.mark_at(&ids[MOST - 1], start + Duration::from_secs(10));
        assert_eq!(left.rooms.lock().unwrap().len(), MOST);
        assert!(left.is_left(&ids[0]), "the oldest stays");
    }

    #[test]
    fn a_room_that_goes_on_looking_joined_is_asked_about_less_and_less_often() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        left.mark_at(room, start);
        // Brought back by a late answer: hidden, not asked about yet.
        assert_eq!(left.look(room, RoomState::Joined, at(2)), Look::Hide);
        assert_eq!(left.look(room, RoomState::Joined, at(10)), Look::Ask(start));
        // One question at a time.
        assert_eq!(left.look(room, RoomState::Joined, at(11)), Look::Hide);
        // Each "no" makes the next pause longer, up to a few minutes.
        let mut now = 12;
        for pause in [30, 60, 300, 300, 300] {
            assert!(!left.answered(room, start, Some(false), at(now)));
            assert_eq!(
                left.look(room, RoomState::Joined, at(now + pause - 1)),
                Look::Hide
            );
            assert_eq!(
                left.look(room, RoomState::Joined, at(now + pause)),
                Look::Ask(start)
            );
            now += pause + 1;
        }
        assert!(left.is_left(room));
    }

    #[test]
    fn a_question_that_fails_is_not_an_answer() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        left.mark_at(room, start);
        assert_eq!(left.look(room, RoomState::Joined, at(10)), Look::Ask(start));
        // No answer: asked again, after the pause before the first question.
        assert!(!left.answered(room, start, None, at(15)));
        assert_eq!(left.look(room, RoomState::Joined, at(24)), Look::Hide);
        assert_eq!(left.look(room, RoomState::Joined, at(25)), Look::Ask(start));
        // The first real answer is still the first: the pause after it is the shortest.
        assert!(!left.answered(room, start, Some(false), at(26)));
        assert_eq!(left.look(room, RoomState::Joined, at(55)), Look::Hide);
        assert_eq!(left.look(room, RoomState::Joined, at(56)), Look::Ask(start));
    }

    #[test]
    fn the_server_saying_the_account_is_in_brings_the_room_back() {
        let left = LeftRooms::default();
        let room = room_id!("!back:example.org");
        let start = Instant::now();
        left.mark_at(room, start);
        let asked = start + Duration::from_secs(10);
        assert_eq!(left.look(room, RoomState::Joined, asked), Look::Ask(start));
        assert!(left.answered(room, start, Some(true), asked));
        assert!(!left.is_left(room));
        assert_eq!(left.look(room, RoomState::Joined, asked), Look::Show);
    }

    #[test]
    fn an_answer_about_an_earlier_leaving_does_not_undo_a_later_one() {
        let left = LeftRooms::default();
        let room = room_id!("!again:example.org");
        let start = Instant::now();
        left.mark_at(room, start);
        let asked = start + Duration::from_secs(10);
        assert_eq!(left.look(room, RoomState::Joined, asked), Look::Ask(start));
        // Meanwhile joined and left again; then the old question is answered "joined".
        left.clear(room);
        let again = start + Duration::from_secs(11);
        left.mark_at(room, again);
        assert!(!left.answered(room, start, Some(true), again));
        assert!(left.is_left(room));
        // The newer leaving has its own question, in time.
        assert_eq!(
            left.look(room, RoomState::Joined, again + Duration::from_secs(10)),
            Look::Ask(again)
        );
    }

    #[test]
    fn the_list_is_woken_to_ask_about_a_room_it_shows_joined() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        let start = Instant::now();
        left.mark_at(room, start);
        // Nothing shows it: nothing to wake for.
        assert_eq!(left.next_ask(), None);
        assert_eq!(left.look(room, RoomState::Joined, start), Look::Hide);
        assert_eq!(left.next_ask(), Some(start + ASK_AFTER));
        // Woken, the list looks again; a room it no longer shows is not woken for again.
        left.woke(start + ASK_AFTER);
        assert_eq!(left.next_ask(), None);
        // While a question is on its way, the answer is what wakes the list.
        assert_eq!(
            left.look(room, RoomState::Joined, start + ASK_AFTER),
            Look::Ask(start)
        );
        assert_eq!(left.next_ask(), None);
        left.answered(room, start, Some(false), start + ASK_AFTER);
        assert_eq!(
            left.look(room, RoomState::Joined, start + ASK_AFTER),
            Look::Hide
        );
        assert_eq!(left.next_ask(), Some(start + ASK_AFTER + pause(1)));
        // The server says it is gone: nothing to ask about.
        assert_eq!(
            left.look(room, RoomState::Left, start + ASK_AFTER),
            Look::Hide
        );
        assert_eq!(left.next_ask(), None);
    }

    #[tokio::test]
    async fn the_list_is_made_again_when_a_question_is_due_or_answered() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        // Left long enough ago that the question is due now.
        let now = Instant::now();
        left.mark_at(room, now);
        if let Some(entry) = left.rooms.lock().unwrap().get_mut(room) {
            entry.ask_at = now;
            entry.waiting = true;
        }
        tokio::time::timeout(Duration::from_secs(5), left.due())
            .await
            .expect("woken when the question is due");
        assert_eq!(left.next_ask(), None, "woken once");
        // An answer wakes it too, even when it came while nobody was waiting.
        left.wake.notify_one();
        tokio::time::timeout(Duration::from_secs(5), left.due())
            .await
            .expect("woken by the answer");
    }

    #[test]
    fn an_invitation_or_a_knock_after_leaving_is_news() {
        let left = LeftRooms::default();
        let start = Instant::now();
        for state in [RoomState::Invited, RoomState::Knocked] {
            // A declined invitation (or a withdrawn knock) that a late answer brings
            // back looking joined stays hidden...
            let room = room_id!("!declined:example.org");
            left.mark_at(room, start);
            assert!(left.gone_as(room, RoomState::Joined));
            assert_eq!(left.look(room, RoomState::Joined, start), Look::Hide);
            // ...but an invitation or a knock that comes later is shown.
            assert!(!left.gone_as(room, state));
            assert_eq!(left.look(room, state, start), Look::Show);
            assert!(!left.is_left(room));
            assert!(!left.gone_as(room, RoomState::Joined));
        }
    }

    #[tokio::test]
    async fn an_invitation_to_a_room_left_here_has_the_list_and_the_spaces_made_again() {
        let left = LeftRooms::default();
        let room = room_id!("!asked:example.org");
        left.mark(room);
        assert_eq!(
            left.look(room, RoomState::Invited, Instant::now()),
            Look::Show
        );
        tokio::time::timeout(Duration::from_secs(5), left.due())
            .await
            .expect("made again without the room left out");
        // Once: shown again, the invitation is no longer news.
        assert_eq!(
            left.look(room, RoomState::Invited, Instant::now()),
            Look::Show
        );
        let again = tokio::time::timeout(Duration::from_millis(50), left.due()).await;
        assert!(again.is_err(), "nothing new to make them again for");
    }

    #[test]
    fn a_room_left_here_is_gone_whatever_it_looks_like() {
        let left = LeftRooms::default();
        let room = room_id!("!gone:example.org");
        assert!(!left.gone_as(room, RoomState::Joined));
        left.mark(room);
        for state in [RoomState::Joined, RoomState::Left, RoomState::Banned] {
            assert!(left.gone_as(room, state));
        }
    }

    /// Whoever looks a room up is told which of the three it was: each has words for them.
    #[tokio::test]
    async fn a_room_to_work_with_is_there_or_it_is_said_why_not() {
        use crate::matrix::spaces::fake;

        let rooms = serde_json::json!({
            "join": { "!here:localhost": fake::joined(false, vec![]) },
            "leave": { "!was:localhost": { "timeline": { "events": [] } } },
        });
        let server = fake::Server::start(rooms).await;
        let client = fake::client(&server).await;
        let left = LeftRooms::default();
        let look = |room: &str| room_here(&client, &left, room).map(|_| ());

        assert_eq!(look("!here:localhost"), Ok(()));
        assert_eq!(look("not a room"), Err(NoRoom::NotAnId));
        assert_eq!(look("!never:localhost"), Err(NoRoom::Unknown));
        assert_eq!(look("!was:localhost"), Err(NoRoom::NotIn));
        // Left a moment ago: a late answer has it look joined.
        left.mark(room_id!("!here:localhost"));
        assert_eq!(look("!here:localhost"), Err(NoRoom::NotIn));
        // What is there at all is another question.
        for room in ["!here:localhost", "!was:localhost"] {
            assert!(known_room(&client, room).is_ok());
        }
    }

    #[test]
    fn only_rooms_that_looked_joined_at_the_start_and_are_not_on_the_servers_list_are_found() {
        let (kept, stale, left_here, new) = (
            room_id!("!kept:example.org"),
            room_id!("!stale:example.org"),
            room_id!("!left:example.org"),
            room_id!("!new:example.org"),
        );
        let set = |ids: &[&RoomId]| -> HashSet<OwnedRoomId> {
            ids.iter().map(|id| (*id).to_owned()).collect()
        };
        let at_start = set(&[kept, stale, left_here]);
        // One was left here since and looks left; one was joined since.
        let joined_now = [kept, stale, new];
        assert_eq!(
            not_in_after_all(&at_start, joined_now, &set(&[kept])),
            [stale.to_owned()]
        );
        // What the server lists is never found, and what was joined since never is.
        assert!(not_in_after_all(&at_start, joined_now, &set(&[kept, stale])).is_empty());
        assert_eq!(
            not_in_after_all(&at_start, joined_now, &set(&[])),
            [kept.to_owned(), stale.to_owned()]
        );
    }

    #[test]
    fn a_room_found_left_at_the_start_is_asked_about_as_after_one_answer() {
        let left = LeftRooms::default();
        let (found, before) = (
            room_id!("!found:example.org"),
            room_id!("!before:example.org"),
        );
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        // Left here a moment before the server answered: stays as it is.
        left.mark_at(before, start);
        left.mark_not_in(&[found.to_owned(), before.to_owned()], at(5));
        assert!(left.is_left(found));
        assert_eq!(left.look(found, RoomState::Joined, at(5 + 29)), Look::Hide);
        assert_eq!(
            left.look(found, RoomState::Joined, at(5 + 30)),
            Look::Ask(at(5))
        );
        assert_eq!(
            left.look(before, RoomState::Joined, at(10)),
            Look::Ask(start)
        );
    }

    #[tokio::test]
    async fn rooms_left_in_an_earlier_session_are_found_with_one_question() {
        let (kept, stale, new) = (
            room_id!("!kept:localhost"),
            room_id!("!stale:localhost"),
            room_id!("!new:localhost"),
        );
        let server = testing::Server {
            joined: vec![kept.as_str(), stale.as_str(), new.as_str()],
            server_joined: vec![kept.as_str()],
            ..testing::Server::default()
        };
        let seen = server.seen.clone();
        let client = server.client().await;
        let asked = || {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|path| path.ends_with("/joined_rooms"))
                .count()
        };
        let left = LeftRooms::default();
        // The one the server does not list either came with the first sync: not checked.
        let at_start = [kept, stale].into_iter().map(ToOwned::to_owned).collect();
        check_at_start(client.clone(), left.clone(), at_start).await;
        assert!(left.is_left(stale));
        assert!(!left.is_left(kept) && !left.is_left(new));
        assert_eq!(asked(), 1);
        tokio::time::timeout(Duration::from_secs(5), left.due())
            .await
            .expect("the list and the spaces are made again without it");
        // Asked once a session, however often the sync catches up.
        let left = LeftRooms::default();
        let mut check = StartCheck::new(&client);
        check.caught_up(&client, &left);
        check.caught_up(&client, &left);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !left.is_left(stale) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("found at the start of this session too");
        assert_eq!(asked(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn without_an_answer_or_without_rooms_nothing_is_found_or_asked_again() {
        use crate::matrix::spaces::fake;
        let stale = room_id!("!stale:localhost");
        // This server cannot say which rooms the account is in.
        let server = fake::Server::start(serde_json::json!({ "join": {
            "!stale:localhost": fake::joined(false, vec![]),
        } }))
        .await;
        let client = fake::client(&server).await;
        let asked = || {
            server
                .requests()
                .iter()
                .filter(|request| request.path.ends_with("/joined_rooms"))
                .count()
        };
        let left = LeftRooms::default();
        check_at_start(client.clone(), left.clone(), HashSet::new()).await;
        assert_eq!(asked(), 0);
        check_at_start(client, left.clone(), HashSet::from([stale.to_owned()])).await;
        assert!(!left.is_left(stale));
        assert_eq!(asked(), 1);
    }

    #[tokio::test]
    async fn the_server_is_asked_which_rooms_the_account_is_in() {
        let client = testing::Server {
            server_joined: vec!["!in:localhost"],
            ..testing::Server::default()
        }
        .client()
        .await;
        let joined = server_joined(&client).await.expect("an answer");
        assert!(joined.contains(room_id!("!in:localhost")));
        assert!(!joined.contains(room_id!("!out:localhost")));
    }

    #[tokio::test]
    async fn rooms_that_fall_due_together_are_asked_about_with_one_question() {
        let rooms = [room_id!("!one:localhost"), room_id!("!two:localhost")];
        let server = testing::Server {
            joined: rooms.iter().map(|room| room.as_str()).collect(),
            ..testing::Server::default()
        };
        let seen = server.seen.clone();
        let client = server.client().await;
        let left = LeftRooms::default();
        let now = Instant::now();
        for room in rooms {
            left.mark_at(room, now);
            // Due at once.
            if let Some(entry) = left.rooms.lock().unwrap().get_mut(room) {
                entry.ask_at = now;
            }
        }
        for room in rooms {
            assert!(left.hides(&client.get_room(room).unwrap()));
        }
        let unanswered = || {
            let entries = left.rooms.lock().unwrap();
            rooms.iter().any(|room| entries[*room].answers == 0)
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while unanswered() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("both are answered");
        let asked = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.ends_with("/joined_rooms"))
            .count();
        assert_eq!(asked, 1);
        assert!(rooms.iter().all(|room| left.is_left(room)));
    }
}
