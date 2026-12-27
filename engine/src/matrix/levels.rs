//! The roles and permissions of a room (`m.room.power_levels`), changed one at a time.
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
use matrix_sdk::ruma::events::room::power_levels::{RoomPowerLevels, RoomPowerLevelsSource};
use matrix_sdk::ruma::room_version_rules::AuthorizationRules;
use matrix_sdk::ruma::{Int, OwnedRoomId, OwnedUserId, RoomId, UserId};
use serde_json::{Map, Value};

use super::manage::{Failed, PermissionsEdit, RoomPermissions, failed, numeric_level};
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

/// The level that a permission needs.
type Of = fn(&RoomPermissions) -> i64;

/// The field of the event that each permission of the window stands for.
const PERMISSIONS: [(&str, Of); 6] = [
    (MESSAGES, |permissions| permissions.send_messages),
    ("invite", |permissions| permissions.invite),
    ("kick", |permissions| permissions.kick),
    ("ban", |permissions| permissions.ban),
    ("redact", |permissions| permissions.redact),
    ("state_default", |permissions| permissions.change_settings),
];
const MESSAGES: &str = "events_default";

/// What the event holds, as it came.
type Levels = Map<String, Value>;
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
    change(room, turns, WHAT, |levels| {
        with_role(levels, user, level.into()).ok_or_else(|| unreadable(WHAT))
    })
    .await
}

/// Changes the permissions of `room` that `edit` changes. One that somebody else has given
/// another level meanwhile gets the one of `edit` all the same: it was meant.
pub(super) async fn set_permissions(
    room: &Room,
    turns: &Turns,
    edit: &PermissionsEdit,
) -> Result<(), Failed> {
    const WHAT: &str = "update room permissions";
    let rules = room.clone_info().room_version_rules_or_default();
    let creators = room.creators().ok_or_else(|| unreadable(WHAT))?;
    change(room, turns, WHAT, |levels| {
        let now =
            understood(levels, &rules.authorization, creators).ok_or_else(|| unreadable(WHAT))?;
        with_permissions(levels, &now, room.own_user_id(), edit)
    })
    .await
}

/// Makes the change `edit` in the levels that the server has. It says itself why it cannot.
async fn change(
    room: &Room,
    turns: &Turns,
    what: &'static str,
    edit: impl FnOnce(&mut Levels) -> Result<(), String>,
) -> Result<(), Failed> {
    let turn = turns.of(room.room_id());
    let Ok(_turn) = rt::timeout(WAIT, turn.lock()).await else {
        return Err(format!("Could not {what}: another change is still under way.").into());
    };
    let content = on_server::state(room, StateEventType::RoomPowerLevels, "", ASK)
        .await
        .map_err(|no| match no {
            NoState::NotThere(_) => {
                format!("Could not {what}: the server knows of no levels here.")
            }
            NoState::Failed(_) | NoState::Late => no.told(what),
        })?;
    let before = read(content.json().get()).ok_or_else(|| unreadable(what))?;
    let mut levels = before.clone();
    edit(&mut levels)?;
    if levels == before {
        // They are what they were to be.
        return Ok(());
    }
    let once = room.client().request_config().disable_retry();
    room.send_state_event_raw("m.room.power_levels", "", Value::from(levels))
        .with_request_config(once)
        .await
        .map(|_| ())
        .map_err(|err| failed(what, &err))
}

fn unreadable(what: &str) -> String {
    format!("Could not {what}: the room's levels could not be read.")
}

/// Whether `user` made `room` and the rooms of its version put who did above all levels, from
/// version 12 on. They must not be among the levels then.
fn always_above_all(room: &Room, user: &UserId) -> bool {
    let rules = room.clone_info().room_version_rules_or_default();
    let creators = || room.creators().unwrap_or_default();
    rules.authorization.explicitly_privilege_room_creators
        && creators().iter().any(|creator| creator == user)
}

fn read(content: &str) -> Option<Levels> {
    if content.len() > MAX_JSON {
        return None;
    }
    serde_json::from_str(content).ok()
}

/// Gives `user` the level `level`, and changes nothing else. `None` if it cannot be told who
/// has which.
fn with_role(levels: &mut Levels, user: &UserId, level: i64) -> Option<()> {
    let default = levels.get("users_default").map_or(Some(0), number);
    if default == Some(level) {
        // What everybody has needs no entry.
        if let Some(users) = levels.get_mut("users") {
            users.as_object_mut()?.remove(user.as_str());
        }
    } else {
        let users = levels
            .entry("users")
            .or_insert_with(|| Map::new().into())
            .as_object_mut()?;
        users.insert(user.as_str().to_owned(), level.into());
    }
    Some(())
}

/// What `levels` mean in a room with these `rules` that `creators` made.
fn understood(
    levels: &Levels,
    rules: &AuthorizationRules,
    creators: Vec<OwnedUserId>,
) -> Option<RoomPowerLevels> {
    let content = serde_json::from_value(levels.clone().into()).ok()?;
    let source = RoomPowerLevelsSource::Original(content);
    Some(RoomPowerLevels::new(source, rules, creators))
}

/// Gives the permissions that `edit` changes their new level, and changes nothing else in
/// `levels`, which are `now`. Nobody can lock themselves out with it: no level that is set here
/// is above their own.
fn with_permissions(
    levels: &mut Levels,
    now: &RoomPowerLevels,
    own: &UserId,
    edit: &PermissionsEdit,
) -> Result<(), String> {
    if !now.user_can_send_state(own, StateEventType::RoomPowerLevels) {
        return Err("You do not have permission to change room permissions.".to_owned());
    }
    let own_level = now.for_user(own);
    let now = RoomPermissions::from_levels(now);
    for (field, of) in PERMISSIONS {
        let level = of(&edit.next);
        if level == of(&edit.shown) || level == of(&now) {
            continue;
        }
        let level = Int::new(level).ok_or("That permission level is out of range.")?;
        if own_level < level {
            let own_level = numeric_level(own_level);
            return Err(format!(
                "You cannot set a permission above your own level ({own_level})."
            ));
        }
        levels.insert(field.to_owned(), i64::from(level).into());
        if field == MESSAGES
            && let Some(events) = levels.get_mut("events").and_then(Value::as_object_mut)
        {
            // The level of all that is sent holds for messages too, once they have none of
            // their own.
            events.remove("m.room.message");
        }
    }
    Ok(())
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
    use crate::manage::PermAction;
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
        let changed = |content: Value, level| {
            let mut levels = read(&content.to_string())?;
            with_role(&mut levels, bob, level)?;
            Some(Value::from(levels))
        };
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
        // Nobody has a level of their own, and that is what is wanted.
        for alone in [json!({ "invite": 50 }), json!({ "users_default": 0 })] {
            assert_eq!(changed(alone.clone(), 0), Some(alone));
        }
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

    /// What `own` saves in a room with the levels `content`, whose window was opened with those
    /// of `shown` and in which `change` was made then.
    fn saved(
        content: &Value,
        own: &str,
        shown: RoomPermissions,
        change: impl FnOnce(&mut RoomPermissions),
        rules: &AuthorizationRules,
    ) -> Result<Value, String> {
        let mut edit = PermissionsEdit::of(shown);
        change(&mut edit.next);
        let mut levels = read(&content.to_string()).unwrap();
        let creators = vec![user_id!("@creator:x").to_owned()];
        let now = understood(&levels, rules, creators).unwrap();
        with_permissions(&mut levels, &now, own.try_into().unwrap(), &edit)?;
        Ok(levels.into())
    }

    /// What the window shows of `content`.
    fn permissions(content: &Value) -> RoomPermissions {
        let levels = read(&content.to_string()).unwrap();
        let levels = understood(&levels, &AuthorizationRules::V11, Vec::new());
        RoomPermissions::from_levels(&levels.unwrap())
    }

    #[test]
    fn each_permission_of_the_window_changes_what_it_is_called_and_nothing_else() {
        let content = json!({ "users": { "@admin:x": 100 }, "x": [1], "events": { "y": 5 } });
        let shown = permissions(&content);
        for action in PermAction::ALL {
            let change = |next: &mut RoomPermissions| action.set(next, 75);
            let rules = &AuthorizationRules::V11;
            let saved = saved(&content, "@admin:x", shown, change, rules).unwrap();
            let now = permissions(&saved);
            for other in PermAction::ALL {
                let expected = if other == action {
                    75
                } else {
                    other.get(&shown)
                };
                assert_eq!(other.get(&now), expected, "{other:?} after {action:?}");
            }
            let kept = |key: &str| saved[key] == content[key];
            assert!(kept("users") && kept("x") && kept("events"), "{saved}");
            assert_eq!(saved.as_object().unwrap().len(), 4, "{saved}");
        }
    }

    #[test]
    fn the_level_of_messages_becomes_that_of_all_that_is_sent() {
        let content = json!({
            "users": { "@admin:x": 100 },
            "events": { "m.room.message": 25, "m.room.tombstone": 100 },
        });
        let shown = permissions(&content);
        assert_eq!(shown.send_messages, 25);
        let rules = &AuthorizationRules::V11;
        let set = |level| {
            saved(
                &content,
                "@admin:x",
                shown,
                |p| p.send_messages = level,
                rules,
            )
        };
        assert_eq!(
            set(0),
            Ok(json!({
                "users": { "@admin:x": 100 },
                "events_default": 0,
                "events": { "m.room.tombstone": 100 },
            }))
        );
        assert_eq!(set(25), Ok(content.clone()), "not changed");
    }

    /// The levels as the server has them count, not those the window was opened with.
    #[test]
    fn nobody_gives_more_than_they_have_or_locks_themselves_out() {
        let content = json!({ "users": { "@mod:x": 50, "@low:x": 40 }, "state_default": 40 });
        let shown = permissions(&content);
        let rules = &AuthorizationRules::V11;
        let set = |own, change: fn(&mut RoomPermissions)| {
            saved(&content, own, shown, change, rules).map(|_| ())
        };
        assert_eq!(set("@mod:x", |p| p.change_settings = 50), Ok(()));
        let said = set("@mod:x", |p| p.ban = 100).unwrap_err();
        assert!(said.contains("above your own level (50)"), "{said}");
        let said = set("@low:x", |p| p.change_settings = 50).unwrap_err();
        assert!(said.contains("above your own level (40)"), "{said}");
        let said = set("@nobody:x", |p| p.invite = 0).unwrap_err();
        assert!(said.contains("do not have permission"), "{said}");

        // One above them that they did not touch is nothing they give.
        let mut higher = content.clone();
        higher["ban"] = 100.into();
        let invite = |p: &mut RoomPermissions| p.invite = 40;
        assert!(saved(&higher, "@mod:x", shown, invite, rules).is_ok());
        // The level that is needed for this is another one: it stays as it is.
        let mut own = content;
        own["events"] = json!({ "m.room.power_levels": 50 });
        assert!(saved(&own, "@mod:x", shown, |p| p.change_settings = 0, rules).is_ok());
    }

    /// From version 12 on they are above all levels, and must not be among them.
    #[test]
    fn who_made_a_room_of_version_12_may_set_any_level_in_it() {
        let content = json!({ "events": { "m.room.tombstone": 150 } });
        let set = |rules| {
            let change = |p: &mut RoomPermissions| p.change_settings = 100;
            saved(&content, "@creator:x", permissions(&content), change, rules)
        };
        assert_eq!(
            set(&AuthorizationRules::V12),
            Ok(json!({ "events": { "m.room.tombstone": 150 }, "state_default": 100 }))
        );
        assert!(set(&AuthorizationRules::V11).is_err());
    }

    #[tokio::test]
    async fn without_the_levels_of_the_server_nothing_is_sent() {
        let synced = || {
            let levels = json!({ "users": { fake::ME: 100 } });
            fake::joined(false, vec![fake::state("m.room.power_levels", "", levels)])
        };
        for (asked, why) in [
            (refused(404, "M_NOT_FOUND"), "knows of no levels here."),
            (refused(403, "M_FORBIDDEN"), "not allowed"),
            (Reply::Json("[]".to_owned()), "could not be read."),
        ] {
            let (server, room) = room_on(synced(), asked, taken()).await;
            let said = moderator(&room, &Turns::default()).await.unwrap_err();
            assert!(
                said.starts_with("Could not change that member's role: ") && said.ends_with(why),
                "{said}"
            );
            let edit = PermissionsEdit {
                next: RoomPermissions {
                    invite: 50,
                    ..RoomPermissions::default()
                },
                ..PermissionsEdit::default()
            };
            let done = set_permissions(&room, &Turns::default(), &edit).await;
            let said = done.map_err(Failed::could_not).unwrap_err();
            assert!(
                said.starts_with("Could not update room permissions: ") && said.ends_with(why),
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
