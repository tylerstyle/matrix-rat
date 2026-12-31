//! Lists that the account keeps in one event each (`m.ignored_user_list`, `m.direct`),
//! changed one entry at a time.
//!
//! To change one entry all of the event is sent. So a change is made in what the server has at
//! that moment, never in what the store has: that can be behind another device of the user's,
//! and right after a login it has nothing yet, so that sending it would empty the list. It is
//! changed as the JSON it is: what this client does not know stays.
//!
//! Between the answer and what is sent then another device can still change the list, and that
//! is lost: Matrix cannot be told to take an event only in place of a certain other one. So
//! nothing is done in between, and what the server did not take is not sent once more by
//! itself. Changes made here wait for each other: those of the ignored people in
//! `super::safety`, those of the direct chats in [`DirectChats`].

use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::config::RequestConfig;
use matrix_sdk::ruma::api::client::config::{get_global_account_data, set_global_account_data};
use matrix_sdk::ruma::api::client::membership::forget_room;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::{AnyGlobalAccountDataEventContent, GlobalAccountDataEventType};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{RoomId, UserId};
use matrix_sdk::{Client, Room, RoomState};
use matrix_sdk_base::StateChanges;
use serde_json::{Map, Value};

use super::late_members::LateMembers;
use super::manage::{Failed, failed};
use super::reason::explain;
use super::requests::{STEP, TOO_SLOW};
use crate::{logsafe, rt};

/// How long the server gets to say what is on a list.
const ASK: Duration = Duration::from_secs(10);
/// How long a change to the direct chats waits for the ones before it. With [`ASK`] that is one
/// [`STEP`], and sending gets another.
const WAIT: Duration = STEP.saturating_sub(ASK);
/// The longest list that is changed or stored here, in bytes. One of thousands of people or chats has a
/// few hundred thousand.
const MAX_JSON: usize = 4 * 1024 * 1024;

/// What such an event holds, as it came.
pub(super) type List = Map<String, Value>;

/// Why a list was not changed.
pub(super) enum NotChanged {
    /// Another change was still under way: nothing was sent.
    Busy,
    /// The server did not hand it out: nothing was sent.
    NotHad(matrix_sdk::Error),
    /// The same, since it did not answer within [`ASK`].
    Late,
    /// What the server has is no list that is understood here: it is left alone.
    Unreadable,
    /// It is longer than [`MAX_JSON`], and left alone, too.
    TooLong,
    /// The server did not take the change, or did not say so.
    NotTaken(matrix_sdk::Error),
    /// It was sent, and the server did not say within a [`STEP`] whether it took it.
    Unanswered,
}

impl NotChanged {
    /// For the user, after a "could not …:" of the asker's own. The log gets a line too.
    pub fn told(&self) -> String {
        let (why, said) = match self {
            Self::NotHad(err) | Self::NotTaken(err) => (logsafe::kind(err), explain(err)),
            Self::Late | Self::Unanswered => (logsafe::TIMED_OUT, String::new()),
            Self::Busy => return "another change is still under way".to_owned(),
            Self::Unreadable => {
                tracing::warn!("a list of the account could not be read");
                return "the list on the server could not be read".to_owned();
            }
            Self::TooLong => {
                tracing::warn!("a list of the account is too long");
                return "the list on the server is too long".to_owned();
            }
        };
        tracing::warn!(%why, "could not change a list of the account");
        if why.timed_out() {
            TOO_SLOW.to_owned()
        } else {
            said
        }
    }

    /// Whether asking again would bring the same: the server refuses, or has what nobody here
    /// can read. (That it is asked too much is no refusal.)
    pub fn is_final(&self) -> bool {
        match self {
            Self::NotHad(err) => err.as_client_api_error().is_some_and(|err| {
                err.status_code.is_client_error() && err.status_code.as_u16() != 429
            }),
            Self::Unreadable | Self::TooLong => true,
            Self::Late | Self::Busy | Self::NotTaken(_) | Self::Unanswered => false,
        }
    }

    /// "Could not `what`: …".
    pub fn failed(self, what: &'static str) -> Failed {
        match self {
            // Here the server may have taken it all the same.
            Self::NotTaken(err) => failed(what, &err),
            Self::Unanswered => Failed::unanswered(what),
            Self::Busy | Self::NotHad(_) | Self::Late | Self::Unreadable | Self::TooLong => {
                format!("Could not {what}: {}", self.told()).into()
            }
        }
    }

    /// The same for something that needs the list of direct chats first, and was not begun
    /// without it.
    pub fn first(self, what: &'static str) -> Failed {
        let list = "your list of direct chats";
        let why = self.told();
        match self {
            Self::TooLong => format!("Could not {what}: {list} is too long"),
            Self::Busy
            | Self::NotHad(_)
            | Self::Late
            | Self::Unreadable
            | Self::NotTaken(_)
            | Self::Unanswered => format!("Could not {what}: {list} could not be fetched: {why}"),
        }
        .into()
    }
}

/// What came of a change.
pub(super) struct Changed {
    /// The list as the server has it then.
    pub list: List,
    /// Whether it was sent. It is not where it was so already, and the sync has nothing to tell
    /// then.
    pub sent: bool,
}

/// Makes the change `edit` in the list `kind` that the server has. An `edit` that gives `None`
/// does not understand the list.
pub(super) async fn change(
    client: &Client,
    kind: GlobalAccountDataEventType,
    edit: impl FnOnce(&mut List) -> Option<()>,
) -> Result<Changed, NotChanged> {
    let own = own_id(client)?;
    let before = list_in(ask(client, kind.clone(), client.request_config()).await?)?;
    let mut list = before.clone();
    edit(&mut list).ok_or(NotChanged::Unreadable)?;
    let sent = list != before;
    if sent {
        let content = Raw::new(&list).map_err(|_| NotChanged::Unreadable)?;
        let send = set_global_account_data::v3::Request::new_raw(
            own.to_owned(),
            kind,
            content.cast_unchecked(),
        );
        let once = client.request_config().disable_retry();
        let answer = client.send(send).with_request_config(once);
        let answer = rt::timeout(STEP, answer).await;
        let answer = answer.map_err(|_| NotChanged::Unanswered)?;
        answer.map_err(|err| NotChanged::NotTaken(err.into()))?;
    }
    Ok(Changed { list, sent })
}

/// The list `kind` as the server has it, asked for by one request: whoever asks here asks again
/// himself.
pub(super) async fn now(
    client: &Client,
    kind: GlobalAccountDataEventType,
) -> Result<List, NotChanged> {
    list_in(ask(client, kind, client.request_config().disable_retry()).await?)
}

fn own_id(client: &Client) -> Result<&UserId, NotChanged> {
    client.user_id().ok_or(NotChanged::NotHad(
        matrix_sdk::Error::AuthenticationRequired,
    ))
}

/// What the server has as the list `kind`; `None` if nothing was ever kept there.
async fn ask(
    client: &Client,
    kind: GlobalAccountDataEventType,
    config: RequestConfig,
) -> Result<Option<Raw<AnyGlobalAccountDataEventContent>>, NotChanged> {
    let ask = get_global_account_data::v3::Request::new(own_id(client)?.to_owned(), kind);
    let ask = client.send(ask).with_request_config(config);
    match rt::timeout(ASK, ask).await {
        Ok(Ok(answer)) if answer.account_data.json().get().len() > MAX_JSON => {
            Err(NotChanged::TooLong)
        }
        Ok(Ok(answer)) => Ok(Some(answer.account_data)),
        Ok(Err(err)) if err.client_api_error_kind() == Some(&ErrorKind::NotFound) => Ok(None),
        Ok(Err(err)) => Err(NotChanged::NotHad(err.into())),
        Err(_) => Err(NotChanged::Late),
    }
}

/// The list in what the server has; an empty one, if nothing was ever kept there.
fn list_in(content: Option<Raw<AnyGlobalAccountDataEventContent>>) -> Result<List, NotChanged> {
    match content {
        Some(content) => read(content.json().get()).ok_or(NotChanged::Unreadable),
        None => Ok(List::new()),
    }
}

fn read(content: &str) -> Option<List> {
    serde_json::from_str(content).ok()
}

/// The account's direct chats (`m.direct`), for all that changes which rooms are one. Whoever does
/// waits for the change before.
///
/// Some of it the SDK does by itself, in the list that the store has: it marks a room when an
/// invitation to a direct chat is accepted, and takes one out that is forgotten. So the store gets
/// the list of the server right before. (An answer of the sync that was under way can still put an
/// older one back, if two changes came from elsewhere at that moment.)
#[derive(Clone, Default)]
pub(super) struct DirectChats {
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The SDK loads the members of a direct chat whose invitation is accepted.
    late_members: LateMembers,
}

impl DirectChats {
    pub fn with_late_members(mut self, late_members: LateMembers) -> Self {
        self.late_members = late_members;
        self
    }

    async fn turn(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, NotChanged> {
        let turn = rt::timeout(WAIT, self.turn.lock()).await;
        turn.map_err(|_| NotChanged::Busy)
    }

    /// Marks `room` as a direct chat with each of `people`, or as none.
    pub async fn mark(&self, room: &Room, people: Option<&[String]>) -> Result<(), NotChanged> {
        let _turn = self.turn().await?;
        let edit = |list: &mut _| mark_direct(list, room.room_id(), people);
        let list = change(&room.client(), GlobalAccountDataEventType::Direct, edit).await;
        list.map(|_| ())
    }

    /// Starts a direct chat with `user`. (For this one the SDK asks the server for the list.)
    pub async fn start(&self, client: &Client, user: &UserId) -> Result<Room, NotChanged> {
        let _turn = self.turn().await?;
        client.create_dm(user).await.map_err(NotChanged::NotTaken)
    }

    /// Does `join`, with which the SDK joins `room`. If that accepts an invitation to a direct
    /// chat, the server is asked for the list first, and without an answer nobody joins.
    ///
    /// (An invitation of which the sync tells only while an address is being joined is marked in
    /// the list that the store has: asking for the list at every room would cost more.)
    pub fn joining<T>(
        &self,
        client: &Client,
        room: &RoomId,
        join: impl Future<Output = T>,
    ) -> impl Future<Output = Result<T, NotChanged>> {
        // On the heap (see `while_a_list_comes`).
        let join = Box::pin(join);
        async move {
            let Some(room) = client.get_room(room) else {
                return Ok(join.await);
            };
            // The question that the SDK asks.
            let marks =
                room.state() == RoomState::Invited && room.is_direct().await.unwrap_or(false);
            let join = self.late_members.while_a_list_comes(&room, join);
            self.with_the_list(client, marks, join).await
        }
    }

    /// Does `work`, in which the SDK changes the list if `changes`.
    async fn with_the_list<T>(
        &self,
        client: &Client,
        changes: bool,
        work: impl Future<Output = T>,
    ) -> Result<T, NotChanged> {
        if !changes {
            return Ok(work.await);
        }
        let _turn = self.turn().await?;
        store_the_list(client).await?;
        Ok(work.await)
    }

    /// Forgets `room`, which was left.
    ///
    /// Without the list of the server the room stays on it: it is forgotten there all the same,
    /// and taken out of the store. That a room is on the list in which nobody is any more says
    /// nothing to anybody, while the list that the store has could take other chats off it.
    ///
    /// (Until the next start the SDK still knows it as a room that was left. If the sync tells of
    /// a list without it before that, the SDK stores it once more, as that: it is not shown, but
    /// stays in the store.)
    pub async fn forget(&self, room: &Room) -> Result<(), logsafe::Why> {
        let client = room.client();
        // (Its time runs from when it is asked for.)
        let forget = async { rt::timeout(STEP, room.forget()).await };
        let listed = is_on_the_list(room);
        let forgotten = match self.with_the_list(&client, listed, forget).await {
            Ok(forgotten) => forgotten,
            Err(not) => {
                let _ = not.told();
                rt::timeout(STEP, forget_apart(&client, room.room_id())).await
            }
        };
        match forgotten {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(logsafe::kind(&err)),
            Err(_) => Err(logsafe::TIMED_OUT),
        }
    }
}

/// Forgets `room` without a look at the list.
async fn forget_apart(client: &Client, room: &RoomId) -> matrix_sdk::Result<()> {
    let request = forget_room::v3::Request::new(room.to_owned());
    client.send(request).await?;
    client.state_store().remove_room(room).await?;
    Ok(())
}

/// Whether the SDK takes `room` off the list when it is forgotten.
fn is_on_the_list(room: &Room) -> bool {
    room.direct_targets_length() != 0
}

/// Gives the store the list of direct chats just as the server has it. The SDK changes only a list
/// that it can read: with any other the room is joined or forgotten, and the list stays.
async fn store_the_list(client: &Client) -> Result<(), NotChanged> {
    let kind = GlobalAccountDataEventType::Direct;
    let list = ask(client, kind.clone(), client.request_config()).await?;
    let list = list.as_ref().map_or("{}", |list| list.json().get());
    let event = format!(r#"{{"type":"{kind}","content":{list}}}"#);
    let event = Raw::from_json_string(event).map_err(|_| NotChanged::Unreadable)?;
    let mut changes = StateChanges::default();
    changes.account_data.insert(kind, event);
    let saved = client.state_store().save_changes(&changes).await;
    saved.map_err(|err| NotChanged::NotHad(err.into()))
}

/// Puts `room` into the list of direct chats (`m.direct`) as one with each of `people`, or
/// takes it out from everybody's.
fn mark_direct(list: &mut List, room: &RoomId, people: Option<&[String]>) -> Option<()> {
    let is_it = |chat: &Value| chat.as_str() == Some(room.as_str());
    let Some(people) = people else {
        list.retain(|_, chats| {
            let Some(chats) = chats.as_array_mut() else {
                return true;
            };
            let before = chats.len();
            chats.retain(|chat| !is_it(chat));
            // Somebody with whom there is no other chat is not kept.
            chats.len() == before || !chats.is_empty()
        });
        return Some(());
    };
    for person in people {
        let chats = list
            .entry(person.as_str())
            .or_insert_with(|| Vec::<Value>::new().into())
            .as_array_mut()?;
        if !chats.iter().any(is_it) {
            chats.push(room.as_str().into());
        }
    }
    Some(())
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod testing {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::matrix::spaces::fake::{ME, Reply, Server};

    /// A server with one list of the account.
    pub struct Account {
        pub server: Server,
    }

    impl Account {
        /// Its sync tells of `rooms`, and of `synced` as the list `kind` if there is one. Asked
        /// for the list it answers `now`, until another is sent. What it has when it is asked
        /// is a moment on its way.
        pub async fn new(kind: &str, rooms: Value, synced: Option<Value>, now: Reply) -> Self {
            let told = synced.map(|content| json!({ "type": kind, "content": content }));
            let sync = json!({
                "next_batch": "s1",
                "rooms": rooms,
                "account_data": { "events": told.into_iter().collect::<Vec<_>>() },
            });
            let (sync, list) = (sync.to_string(), format!("/account_data/{kind}"));
            let invited = sync_rooms(&sync, "invite");
            let now = Arc::new(Mutex::new(now));
            let answer = move |request: &crate::matrix::spaces::fake::Request| {
                if request.path.ends_with("/sync") {
                    return Some(Reply::Json(sync.clone()));
                }
                if request.path.ends_with("/members") {
                    return Some(Reply::Json(r#"{"chunk":[]}"#.to_owned()));
                }
                if request.path.ends_with("/createRoom") {
                    return Some(Reply::Json(json!({ "room_id": MADE }).to_string()));
                }
                if request.method == "POST" && request.path.contains("/join") {
                    let mut invited = invited.iter();
                    let room = invited.find(|&room| request.path.contains(room));
                    let joined = json!({ "room_id": room.map_or(OTHER, String::as_str) });
                    return Some(Reply::Late(joined.to_string()));
                }
                if !request.path.ends_with(&list) {
                    return None;
                }
                let mut now = now.lock().unwrap();
                if request.method == "PUT" {
                    *now = Reply::Json(request.body.clone());
                    return None;
                }
                Some(match &*now {
                    Reply::Json(list) => Reply::Late(list.clone()),
                    other => other.clone(),
                })
            };
            let server = Server::answering(json!({}), Box::new(answer)).await;
            Self { server }
        }

        /// The lists that were sent, in order.
        pub fn sent(&self) -> Vec<Value> {
            let requests = self.server.requests().into_iter();
            requests
                .filter(|request| {
                    request.method == "PUT" && request.path.contains("/account_data/")
                })
                .map(|request| serde_json::from_str(&request.body).unwrap())
                .collect()
        }
    }

    /// The room that the server makes when it is asked for a new one.
    pub const MADE: &str = "!made:localhost";
    /// A room that nobody has invited to.
    pub const OTHER: &str = "!other:localhost";

    fn sync_rooms(sync: &str, kind: &str) -> Vec<String> {
        let sync: Value = serde_json::from_str(sync).unwrap();
        let rooms = sync["rooms"][kind].as_object();
        rooms.map_or_else(Vec::new, |rooms| rooms.keys().cloned().collect())
    }

    /// The rooms of a sync in which Bob invites to each of `chats`: to a direct chat, or not.
    pub fn invitations(chats: &[&str], direct: bool) -> Value {
        let state = |kind: &str, key: &str, content: Value| json!({ "type": kind, "state_key": key, "sender": "@bob:localhost", "content": content });
        let events = json!([
            state(
                "m.room.create",
                "",
                json!({ "creator": "@bob:localhost", "room_version": "10" })
            ),
            state(
                "m.room.member",
                "@bob:localhost",
                json!({ "membership": "join" })
            ),
            state(
                "m.room.member",
                ME,
                json!({ "membership": "invite", "is_direct": direct })
            ),
        ]);
        let invited = chats.iter().map(|&chat| {
            let state = json!({ "invite_state": { "events": events } });
            (chat.to_owned(), state)
        });
        json!({ "invite": Value::Object(invited.collect()) })
    }

    /// Ways of the server not to hand a list out.
    pub fn no_answer() -> Vec<Reply> {
        let refused = r#"{"errcode":"M_FORBIDDEN","error":""}"#.to_owned();
        let broken = r#"{"errcode":"M_UNKNOWN","error":""}"#.to_owned();
        vec![
            Reply::Status(403, refused),
            Reply::Status(500, broken),
            Reply::Never,
        ]
    }

    /// What a server says that has no such list.
    pub fn none_there() -> Reply {
        Reply::Status(404, r#"{"errcode":"M_NOT_FOUND","error":""}"#.to_owned())
    }

    /// Answers that tell nothing of the list, with what the user is told then.
    pub fn no_list() -> Vec<(Reply, &'static str)> {
        let refused = r#"{"errcode":"M_FORBIDDEN","error":""}"#.to_owned();
        vec![
            (Reply::Status(403, refused), "not allowed"),
            (Reply::Json("[]".to_owned()), "could not be read"),
            (too_long(), "too long"),
        ]
    }

    /// A list, but one that is not read here.
    pub fn too_long() -> Reply {
        Reply::Json(json!({ "@bob:localhost": ["x".repeat(MAX_JSON)] }).to_string())
    }

    /// What is no list, or none that the SDK can read.
    pub fn unreadable() -> Vec<Reply> {
        let odd = [
            "[]",
            "null",
            "7",
            r#"{"@dave:localhost":7}"#,
            r#"{"@dave:localhost":["!dave:localhost",7]}"#,
        ];
        odd.map(|odd| Reply::Json(odd.to_owned())).to_vec()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk::ruma::{room_id, user_id};
    use serde_json::json;

    use super::testing::{
        Account, MADE, OTHER, invitations, no_answer, none_there, too_long, unreadable,
    };
    use super::*;
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake::{self, Reply};
    use crate::matrix::{invite, manage};

    const NEW: &str = "!new:localhost";
    const SECOND: &str = "!second:localhost";

    /// Joins `room` as an invitation is accepted, or as a room is joined whose address was given.
    async fn go_in(
        client: &Client,
        direct: &DirectChats,
        room: &str,
        by_address: bool,
    ) -> Result<(), String> {
        if by_address {
            let joined = manage::join(client, &LeftRooms::default(), direct, room, &[]).await;
            return joined.map(|_| ()).map_err(Failed::could_not);
        }
        let room = client.get_room(room.try_into().unwrap()).unwrap();
        match invite::join(&room, direct).await {
            Ok(joined) => {
                joined.unwrap();
                Ok(())
            }
            Err(not) => Err(not.first("join").could_not()),
        }
    }

    fn state_of(client: &Client, room: &str) -> Option<RoomState> {
        let room = client.get_room(room.try_into().unwrap());
        room.map(|room| room.state())
    }

    /// Another device has made a chat since the last sync, or no sync has brought the list yet,
    /// as just after a login: what is on it stays.
    #[tokio::test]
    async fn an_invitation_to_a_direct_chat_that_is_accepted_keeps_the_others() {
        let now = json!({
            "@carol:localhost": ["!carol:localhost"], "@dave:localhost": ["!dave:localhost"],
        });
        let behind = json!({ "@carol:localhost": ["!carol:localhost"] });
        for by_address in [false, true] {
            for synced in [None, Some(behind.clone())] {
                let list = Reply::Json(now.to_string());
                let rooms = invitations(&[NEW], true);
                let account = Account::new("m.direct", rooms, synced.clone(), list).await;
                let client = fake::client(&account.server).await;
                let joined = go_in(&client, &DirectChats::default(), NEW, by_address).await;
                assert_eq!(joined, Ok(()));
                assert_eq!(state_of(&client, NEW), Some(RoomState::Joined));
                let mut expected = now.clone();
                expected["@bob:localhost"] = json!([NEW]);
                let sent = account.sent();
                assert_eq!(
                    sent,
                    [expected],
                    "{by_address}, after a sync with {synced:?}"
                );
            }
        }
        // There is no list yet, or none any more.
        for synced in [None, Some(behind)] {
            let rooms = invitations(&[NEW], true);
            let account = Account::new("m.direct", rooms, synced, none_there()).await;
            let client = fake::client(&account.server).await;
            let joined = go_in(&client, &DirectChats::default(), NEW, false).await;
            assert_eq!(joined, Ok(()));
            assert_eq!(account.sent(), [json!({ "@bob:localhost": [NEW] })]);
        }
    }

    /// The room is joined, and nothing is sent in place of what nobody here understands: least of
    /// all the list that the last sync told of.
    #[tokio::test]
    async fn an_invitation_to_a_direct_chat_leaves_a_list_alone_that_cannot_be_read() {
        for by_address in [false, true] {
            for odd in unreadable() {
                let rooms = invitations(&[NEW], true);
                let behind = json!({ "@carol:localhost": ["!carol:localhost"] });
                let account = Account::new("m.direct", rooms, Some(behind), odd).await;
                let client = fake::client(&account.server).await;
                let joined = go_in(&client, &DirectChats::default(), NEW, by_address).await;
                assert_eq!(joined, Ok(()));
                assert_eq!(state_of(&client, NEW), Some(RoomState::Joined));
                assert_eq!(account.sent(), Vec::<Value>::new());
            }
        }
    }

    #[tokio::test]
    async fn an_invitation_to_a_direct_chat_is_not_accepted_if_the_list_is_too_long() {
        let rooms = invitations(&[NEW], true);
        let account = Account::new("m.direct", rooms, None, too_long()).await;
        let client = fake::client(&account.server).await;
        let joined = go_in(&client, &DirectChats::default(), NEW, false).await;
        let said = "Could not join: your list of direct chats is too long";
        assert_eq!(joined, Err(said.to_owned()));
        assert_eq!(state_of(&client, NEW), Some(RoomState::Invited));
        let stored = client.state_store();
        let stored = stored.get_account_data_event(GlobalAccountDataEventType::Direct);
        assert!(stored.await.unwrap().is_none());
    }

    /// Each is marked by the SDK, in the list that the store has.
    #[tokio::test]
    async fn direct_chats_accepted_and_started_at_once_are_all_on_the_list() {
        let list = Reply::Json(json!({ "@dave:localhost": ["!dave:localhost"] }).to_string());
        let rooms = invitations(&[NEW, SECOND], true);
        let account = Account::new("m.direct", rooms, None, list).await;
        let client = fake::client(&account.server).await;
        let direct = DirectChats::default();
        let carol = user_id!("@carol:localhost");
        let (first, second, started) = tokio::join!(
            go_in(&client, &direct, NEW, false),
            go_in(&client, &direct, SECOND, true),
            direct.start(&client, carol),
        );
        assert_eq!((first, second), (Ok(()), Ok(())));
        assert!(started.is_ok());
        let mut list = account.sent().pop().unwrap();
        // In whichever order they went in.
        let bobs = list["@bob:localhost"].as_array_mut().unwrap();
        bobs.sort_by_key(ToString::to_string);
        let expected = json!({
            "@bob:localhost": [NEW, SECOND], "@carol:localhost": [MADE],
            "@dave:localhost": ["!dave:localhost"],
        });
        assert_eq!(list, expected);
    }

    #[tokio::test]
    async fn an_invitation_to_a_direct_chat_is_not_accepted_without_the_list() {
        for by_address in [false, true] {
            for answer in no_answer() {
                let rooms = invitations(&[NEW], true);
                let account = Account::new("m.direct", rooms, None, answer).await;
                let patience = Duration::from_secs(1);
                let client = fake::impatient_client(&account.server, patience).await;
                let joined = go_in(&client, &DirectChats::default(), NEW, by_address).await;
                let said = joined.unwrap_err();
                let words = "Could not join: your list of direct chats could not be fetched: ";
                assert!(said.starts_with(words), "{said}");
                assert_eq!(state_of(&client, NEW), Some(RoomState::Invited));
                let requests = account.server.requests();
                assert!(!requests.iter().any(|asked| asked.path.contains("/join")));
                assert_eq!(account.sent(), Vec::<Value>::new());
            }
        }
    }

    /// Any other room is joined without a word about the list, whatever the server makes of it.
    #[tokio::test]
    async fn only_an_invitation_to_a_direct_chat_asks_for_the_list() {
        for (room, by_address) in [(NEW, false), (NEW, true), (OTHER, true)] {
            let rooms = invitations(&[NEW], false);
            let account = Account::new("m.direct", rooms, None, Reply::Never).await;
            let client = fake::client(&account.server).await;
            let joined = go_in(&client, &DirectChats::default(), room, by_address).await;
            assert_eq!(joined, Ok(()));
            assert_eq!(state_of(&client, room), Some(RoomState::Joined));
            let requests = account.server.requests();
            let about = |asked: &fake::Request| asked.path.ends_with("/account_data/m.direct");
            assert!(!requests.iter().any(about), "{room}, {by_address}");
        }
    }

    /// The client itself would try again.
    #[tokio::test]
    async fn a_question_what_is_on_a_list_is_one_request() {
        let kind = GlobalAccountDataEventType::IgnoredUserList;
        let failed = Reply::Status(500, r#"{"errcode":"M_UNKNOWN","error":""}"#.to_owned());
        let account = Account::new("m.ignored_user_list", json!({}), None, failed).await;
        let client = fake::client(&account.server).await;
        let answer = now(&client, kind).await;
        assert!(matches!(answer, Err(NotChanged::NotHad(_))));
        let requests = account.server.requests().into_iter();
        let asked = requests.filter(|request| request.path.ends_with("/m.ignored_user_list"));
        assert_eq!(asked.count(), 1);
    }

    #[test]
    fn a_direct_chat_is_marked_and_unmarked_and_the_rest_of_the_list_stays_as_it_came() {
        let room = room_id!("!new:x");
        let after = |list: Value, people: Option<&[&str]>| {
            let mut list = read(&list.to_string())?;
            let people: Option<Vec<String>> =
                people.map(|people| people.iter().map(|&who| who.to_owned()).collect());
            mark_direct(&mut list, room, people.as_deref())?;
            Some(Value::from(list))
        };
        let list = json!({
            "@bob:x": ["!old:x"], "@carol:x": ["!c:x", 7], "@dave:x": [], "odd": { "a": 1 },
        });
        let marked = json!({
            "@bob:x": ["!old:x", "!new:x"], "@carol:x": ["!c:x", 7], "@dave:x": [],
            "odd": { "a": 1 }, "@erin:x": ["!new:x"],
        });
        let both: &[&str] = &["@bob:x", "@erin:x"];
        assert_eq!(after(list.clone(), Some(both)), Some(marked.clone()));
        assert_eq!(after(marked.clone(), Some(both)), Some(marked.clone()));
        assert_eq!(after(marked, None), Some(list.clone()));
        assert_eq!(after(list.clone(), None), Some(list.clone()));
        // Chats with somebody that are no list cannot get one more.
        assert_eq!(after(list, Some(&["odd"])), None);
    }
}
