//! Who has which role in a room (`m.room.power_levels`), changed one at a time.
//!
//! The event holds every level of the room, and to change one all of it is sent. So a change
//! is made in what the server has at that moment, never in what the store has: that can be
//! behind, and sending it takes back what was changed meanwhile, by this client or by another
//! admin. It is changed as the JSON it is: what this client does not know stays.
//!
//! Between the answer and what is sent then somebody else can still change the levels, and
//! that is lost: Matrix cannot be told to take an event only in place of a certain other one.
//! So nothing is done in between, and what the server did not take is not sent once more by
//! itself.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use matrix_sdk::Room;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::{Int, OwnedRoomId, RoomId, UserId};
use serde_json::{Map, Value};

use super::manage::{Failed, failed};
use super::on_server::{self, NoState};
use super::requests::STEP;
use crate::rt;

/// How long the server gets to say what the levels are.
const ASK: Duration = Duration::from_secs(10);
/// How long a change waits for the ones before it. With [`ASK`] it leaves [`STEP`] of
/// [`super::manage::STEPS`] for the sending.
const WAIT: Duration = STEP.saturating_sub(ASK);
/// The longest event that is changed here, in bytes: one has at most 64 KB, and what a server
/// adds has room beside that.
const MAX_JSON: usize = 256 * 1024;

type Turn = tokio::sync::Mutex<()>;

/// Whose turn it is to change the levels of a room: two changes that both read them first
/// would lose one.
#[derive(Clone, Default)]
pub(super) struct Turns(Arc<std::sync::Mutex<HashMap<OwnedRoomId, Weak<Turn>>>>);

impl Turns {
    fn of(&self, room: &RoomId) -> Arc<Turn> {
        let mut rooms = crate::locks::lock_or_recover(&self.0);
        if let Some(turn) = rooms.get(room).and_then(Weak::upgrade) {
            return turn;
        }
        rooms.retain(|_, turn| turn.strong_count() > 0);
        let turn = Arc::default();
        rooms.insert(room.to_owned(), Arc::downgrade(&turn));
        turn
    }
}

/// Gives `user` the level `level` in `room`.
pub(super) async fn set_role(
    room: &Room,
    turns: &Turns,
    user: &UserId,
    level: Int,
) -> Result<(), Failed> {
    const WHAT: &str = "change that member's role";
    if always_above_all(room, user) {
        return Err("Could not change that member's role: who made this room may always do everything in it.".into());
    }
    let turn = turns.of(room.room_id());
    let Ok(_turn) = rt::timeout(WAIT, turn.lock()).await else {
        return Err("Could not change that member's role: another change of roles in this room is still under way.".into());
    };
    let content = on_server::state(room, StateEventType::RoomPowerLevels, "", ASK)
        .await
        .map_err(|no| match no {
            NoState::NotThere(_) => {
                "Could not change that member's role: the server knows of no roles in this room."
                    .to_owned()
            }
            NoState::Failed(_) | NoState::Late => no.told(WHAT),
        })?;
    let content = with_role(content.json().get(), user, level.into()).ok_or(
        "Could not change that member's role: the room's list of roles could not be read.",
    )?;
    let once = room.client().request_config().disable_retry();
    room.send_state_event_raw("m.room.power_levels", "", content)
        .with_request_config(once)
        .await
        .map(|_| ())
        .map_err(|err| failed(WHAT, &err))
}

/// Whether `user` made `room` and the rooms of its version put who did above all levels, from
/// version 12 on. They must not be among the levels then.
fn always_above_all(room: &Room, user: &UserId) -> bool {
    let rules = room.clone_info().room_version_rules_or_default();
    let creators = || room.creators().unwrap_or_default();
    rules.authorization.explicitly_privilege_room_creators
        && creators().iter().any(|creator| creator == user)
}

/// The levels `content` with `level` for `user`, and nothing else changed. `None` if they
/// cannot be read.
fn with_role(content: &str, user: &UserId, level: i64) -> Option<Value> {
    if content.len() > MAX_JSON {
        return None;
    }
    let mut content: Map<String, Value> = serde_json::from_str(content).ok()?;
    let default = content.get("users_default").map_or(Some(0), number);
    let users = content
        .entry("users")
        .or_insert_with(|| Map::new().into())
        .as_object_mut()?;
    if default == Some(level) {
        // What everybody has needs no entry.
        users.remove(user.as_str());
    } else {
        users.insert(user.as_str().to_owned(), level.into());
    }
    Some(content.into())
}

/// A level; in the rooms of the first versions it may be a text.
fn number(level: &Value) -> Option<i64> {
    level
        .as_i64()
        .or_else(|| level.as_str()?.trim().parse().ok())
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use matrix_sdk::ruma::user_id;
    use serde_json::json;

    use super::*;
    use crate::matrix::spaces::fake::{self, Reply};

    const ROOM: &str = "!room:localhost";

    /// The room `joined` on a server that answers for its levels like this, to the question and
    /// to the change.
    async fn room_on(joined: Value, asked: Reply, sent: Reply) -> (fake::Server, Room) {
        let server = fake::Server::answering(
            json!({ "join": { ROOM: joined } }),
            Box::new(move |request| {
                let levels = request.path.contains("/state/m.room.power_levels");
                let answer = || match request.method.as_str() {
                    "PUT" => sent.clone(),
                    _ => asked.clone(),
                };
                levels.then(answer)
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let room = client.get_room(ROOM.try_into().unwrap()).unwrap();
        (server, room)
    }

    fn levels() -> Reply {
        Reply::Json(json!({ "users": { fake::ME: 100 } }).to_string())
    }

    fn taken() -> Reply {
        Reply::Json(r#"{"event_id":"$sent"}"#.to_owned())
    }

    fn refused(status: u16, code: &str) -> Reply {
        Reply::Status(status, json!({ "errcode": code, "error": "" }).to_string())
    }

    async fn moderator(room: &Room, turns: &Turns) -> Result<(), String> {
        let bob = user_id!("@bob:localhost");
        let done = set_role(room, turns, bob, Int::from(50)).await;
        done.map_err(Failed::could_not)
    }

    fn sent(server: &fake::Server) -> usize {
        server.sent_state(ROOM).len()
    }

    #[test]
    fn a_role_is_one_entry_and_the_rest_stays_as_it_came() {
        let bob = user_id!("@bob:x");
        let changed = |content: Value, level| with_role(&content.to_string(), bob, level);
        // In the first versions of rooms a level may be a text.
        let old = json!({ "users_default": "10", "users": { "@bob:x": "50", "@c:x": "+7" } });
        assert_eq!(
            changed(old.clone(), 75),
            Some(json!({ "users_default": "10", "users": { "@bob:x": 75, "@c:x": "+7" } }))
        );
        assert_eq!(
            changed(old, 10),
            Some(json!({ "users_default": "10", "users": { "@c:x": "+7" } }))
        );
        // Nobody had a level of their own, and everybody has none.
        assert_eq!(
            changed(json!({ "x": [1] }), 50),
            Some(json!({ "x": [1], "users": { "@bob:x": 50 } }))
        );
        assert_eq!(
            changed(json!({ "users": { "@bob:x": 50 } }), 0),
            Some(json!({ "users": {} }))
        );
        // What everybody has cannot be read: the entry says it.
        assert_eq!(
            changed(json!({ "users_default": [] }), 0),
            Some(json!({ "users_default": [], "users": { "@bob:x": 0 } }))
        );
        for unreadable in [json!([]), json!({ "users": [] }), json!({ "users": null })] {
            assert_eq!(changed(unreadable.clone(), 50), None, "{unreadable}");
        }
        assert_eq!(changed(json!({ "x": "x".repeat(MAX_JSON) }), 50), None);
    }

    #[tokio::test]
    async fn without_the_levels_of_the_server_nothing_is_sent() {
        let synced = || {
            let levels = json!({ "users": { fake::ME: 100 } });
            fake::joined(false, vec![fake::state("m.room.power_levels", "", levels)])
        };
        for (asked, why) in [
            (refused(404, "M_NOT_FOUND"), "no roles in this room."),
            (refused(403, "M_FORBIDDEN"), "not allowed"),
            (Reply::Json("[]".to_owned()), "could not be read."),
        ] {
            let (server, room) = room_on(synced(), asked, taken()).await;
            let said = moderator(&room, &Turns::default()).await.unwrap_err();
            assert!(
                said.starts_with("Could not change that member's role: ") && said.ends_with(why),
                "{said}"
            );
            assert_eq!(sent(&server), 0, "{said}");
        }
        // It does not answer at all.
        let (server, room) = room_on(synced(), Reply::Never, taken()).await;
        tokio::time::pause();
        let said = moderator(&room, &Turns::default()).await.unwrap_err();
        assert!(said.ends_with(super::super::requests::TOO_SLOW), "{said}");
        assert_eq!(sent(&server), 0);
    }

    /// By the next try somebody else may have changed them.
    #[tokio::test]
    async fn levels_that_the_server_did_not_take_are_not_sent_again() {
        let broken = refused(503, "M_UNKNOWN");
        let (server, room) = room_on(fake::joined(false, Vec::new()), levels(), broken).await;
        assert!(moderator(&room, &Turns::default()).await.is_err());
        assert_eq!(sent(&server), 1);
    }

    /// Whoever made a room of version 12 is above all levels, and must not be among them.
    #[tokio::test]
    async fn who_made_a_room_of_version_12_is_given_no_level() {
        for (version, given) in [("11", true), ("12", false)] {
            let content = json!({
                "room_version": version, "additional_creators": ["@bob:localhost"],
            });
            let mut joined = fake::joined(false, Vec::new());
            joined["state"]["events"][0] = fake::state("m.room.create", "", content);
            let (server, room) = room_on(joined, levels(), taken()).await;
            let result = moderator(&room, &Turns::default()).await;
            assert_eq!(result.is_ok(), given, "{version}: {result:?}");
            assert_eq!(sent(&server), usize::from(given), "{version}");
        }
    }

    #[tokio::test]
    async fn a_change_waits_for_the_one_before_it_in_its_room_only_and_not_for_ever() {
        let (server, room) = room_on(fake::joined(false, Vec::new()), levels(), taken()).await;
        let turns = Turns::default();
        let elsewhere = turns.of("!other:localhost".try_into().unwrap());
        let _elsewhere = elsewhere.lock().await;
        assert_eq!(moderator(&room, &turns).await, Ok(()));
        assert_eq!(sent(&server), 1);

        let before = turns.of(ROOM.try_into().unwrap());
        let held = before.lock().await;
        tokio::time::pause();
        let said = moderator(&room, &turns).await.unwrap_err();
        assert!(said.ends_with("still under way."), "{said}");
        assert_eq!(sent(&server), 1);
        tokio::time::resume();
        drop(held);
        assert_eq!(moderator(&room, &turns).await, Ok(()));
        assert_eq!(sent(&server), 2);
        // A room without a change has no turn.
        drop(before);
        turns.of("!third:localhost".try_into().unwrap());
        assert_eq!(turns.0.lock().unwrap().len(), 2);
    }
}
