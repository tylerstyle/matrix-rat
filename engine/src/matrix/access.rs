//! Who gets into a room, beyond the plain join rules: the spaces whose members may join
//! (`allow` in `m.room.join_rules`), guests (`m.room.guest_access`), and whether the
//! homeserver lists the room in its public directory.
//!
//! The list of spaces is other people's content, and may hold conditions this client
//! does not know. It is read with bounds, and changed as the JSON it is: ruma's types
//! leave out what they do not understand, and sending them back would lose it.

use std::time::Duration;

use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState;
use matrix_sdk::ruma::api::client::room::Visibility;
use matrix_sdk::ruma::api::client::state::get_state_event_for_key;
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::guest_access::{GuestAccess, RoomGuestAccessEventContent};
use matrix_sdk::ruma::{OwnedRoomId, RoomId, RoomVersionId};
use matrix_sdk::{Client, Room, RoomState};
use serde_json::{Map, Value, json};

use super::manage::{ManageEvent, RoomJoinRule, failed, room};
use super::{MatrixEvent, requests};
use crate::rt;
use crate::text::{sanitize_line, truncate};

/// Conditions of a join rule that are read, shown and changed here. A list with more is
/// left alone altogether: what is not shown could not be kept or removed knowingly.
pub const MAX_ALLOW: usize = 100;
/// The longest join rule that is looked at, in bytes. An event has at most 64 KB; what a
/// server adds to it (the content before, for one) has room beside that.
const MAX_JSON: usize = 256 * 1024;
/// How long a space's name may be here, as in the list of spaces.
const NAME_MAX: usize = 255;
/// How long the server gets to say one thing about the room.
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// The one kind of condition the specification knows: being in a room.
const MEMBERSHIP: &str = "m.room_membership";

/// Whether people without an account of their own may join (`m.room.guest_access`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoomGuestAccess {
    /// Also what holds in a room that does not say.
    #[default]
    Forbidden,
    CanJoin,
    Custom,
}

impl RoomGuestAccess {
    pub const ALL: [Self; 2] = [Self::Forbidden, Self::CanJoin];

    pub fn label(self) -> &'static str {
        match self {
            Self::Forbidden => "Forbidden",
            Self::CanJoin => "Can join",
            Self::Custom => "Custom",
        }
    }

    fn to_ruma(self) -> Option<GuestAccess> {
        match self {
            Self::Forbidden => Some(GuestAccess::Forbidden),
            Self::CanJoin => Some(GuestAccess::CanJoin),
            Self::Custom => None,
        }
    }

    /// From the content of the room's `m.room.guest_access`.
    fn from_content(content: &str) -> Option<Self> {
        let content = object(content).ok()?;
        Some(match content.get("guest_access").map(Value::as_str) {
            // An event that was redacted says nothing.
            None | Some(Some("forbidden")) => Self::Forbidden,
            Some(Some("can_join")) => Self::CanJoin,
            Some(_) => Self::Custom,
        })
    }
}

/// Which of the later join rules the version of a room knows, as ruma's rules for the room
/// versions have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownRules {
    pub knock: bool,
    pub restricted: bool,
    pub knock_restricted: bool,
}

impl KnownRules {
    /// `None` for a version ruma does not know.
    pub fn of(version: &RoomVersionId) -> Option<Self> {
        let rules = version.rules()?.authorization;
        Some(Self {
            knock: rules.knocking,
            restricted: rules.restricted_join_rule,
            knock_restricted: rules.knock_restricted_join_rule,
        })
    }
}

/// A space (or another room) whose members may join.
#[derive(Clone, PartialEq, Eq)]
pub struct AllowedSpace {
    /// Only to tell the spaces apart: never shown.
    pub id: String,
    /// Safe to show; `None` for one the user is not in.
    pub name: Option<String>,
}

impl std::fmt::Debug for AllowedSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AllowedSpace(joined: {})", self.name.is_some())
    }
}

/// Why the list of a join rule is not changed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowLock {
    TooLong,
    Unreadable,
}

impl AllowLock {
    pub fn reason(self) -> &'static str {
        match self {
            Self::TooLong => {
                "The list of spaces whose members may join is too long to be changed here."
            }
            Self::Unreadable => {
                "The list of spaces whose members may join could not be read, so it can't be changed here."
            }
        }
    }
}

/// The conditions in a room's join rule.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RoomAllow {
    /// In the order of the list, each once.
    pub spaces: Vec<AllowedSpace>,
    /// Entries this client does not understand. They stay when the list is changed.
    pub others: usize,
    /// Nothing of the list is known then.
    pub locked: Option<AllowLock>,
}

/// Counts only: which spaces open a room is nobody else's business.
impl std::fmt::Debug for RoomAllow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RoomAllow({} spaces, {} others, locked: {:?})",
            self.spaces.len(),
            self.others,
            self.locked
        )
    }
}

/// The room an entry of the list lets the members of in, if it is such an entry.
fn member_of(entry: &Value) -> Option<OwnedRoomId> {
    let entry = entry.as_object()?;
    if entry.get("type")?.as_str()? != MEMBERSHIP {
        return None;
    }
    RoomId::parse(entry.get("room_id")?.as_str()?).ok()
}

/// The list of a join rule, or why it is left alone. No list is an empty one.
fn list(content: &Map<String, Value>) -> Result<&[Value], AllowLock> {
    match content.get("allow") {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(entries)) if entries.len() > MAX_ALLOW => Err(AllowLock::TooLong),
        Some(Value::Array(entries)) => Ok(entries),
        Some(_) => Err(AllowLock::Unreadable),
    }
}

/// A JSON object of the server's or the store's, if it is one and not too long.
fn object(json: &str) -> Result<Map<String, Value>, AllowLock> {
    if json.len() > MAX_JSON {
        return Err(AllowLock::TooLong);
    }
    serde_json::from_str(json).map_err(|_| AllowLock::Unreadable)
}

/// The conditions in the join rule `event`; `name` knows the rooms we are in.
fn read(event: &str, name: impl Fn(&RoomId) -> Option<String>) -> RoomAllow {
    let locked = |lock| RoomAllow {
        locked: Some(lock),
        ..RoomAllow::default()
    };
    let event = match object(event) {
        Ok(event) => event,
        Err(lock) => return locked(lock),
    };
    let Some(content) = event.get("content").and_then(Value::as_object) else {
        return locked(AllowLock::Unreadable);
    };
    let entries = match list(content) {
        Ok(entries) => entries,
        Err(lock) => return locked(lock),
    };
    let mut allow = RoomAllow::default();
    for entry in entries {
        match member_of(entry) {
            Some(id) => {
                if !allow.spaces.iter().any(|space| space.id == id.as_str()) {
                    allow.spaces.push(AllowedSpace {
                        name: name(&id),
                        id: id.into(),
                    });
                }
            }
            None => allow.others += 1,
        }
    }
    allow
}

/// The conditions in the room's join rule, as the store has it.
pub(super) async fn allowed(
    client: &Client,
    room: &Room,
    left: &super::left::LeftRooms,
) -> RoomAllow {
    let raw = match room
        .get_state_event(StateEventType::RoomJoinRules, "")
        .await
    {
        Ok(Some(raw)) => raw,
        Ok(None) => return RoomAllow::default(),
        Err(err) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not read the room's join rule");
            return RoomAllow {
                locked: Some(AllowLock::Unreadable),
                ..RoomAllow::default()
            };
        }
    };
    let event = match &raw {
        RawAnySyncOrStrippedState::Sync(raw) => raw.json().get(),
        RawAnySyncOrStrippedState::Stripped(raw) => raw.json().get(),
    };
    read(event, |id| {
        let room = client.get_room(id)?;
        if room.state() != RoomState::Joined || left.gone(&room) {
            return None;
        }
        let name = truncate(
            sanitize_line(&super::room_display_name(&room)).trim(),
            NAME_MAX,
        );
        Some(if crate::text::is_blank(&name) {
            "Unnamed space".to_owned()
        } else {
            name
        })
    })
}

/// The content `current` of a join rule with `rule` in it, the spaces `add` let in and
/// the spaces `remove` no longer. Everything else stays as it is: conditions and fields
/// this client does not know, and the list also when the new rule does not use it.
fn edited(
    current: &str,
    rule: RoomJoinRule,
    add: &[String],
    remove: &[String],
) -> Result<Value, &'static str> {
    const NOT_HERE: &str = "That join rule cannot be edited here.";
    let mut content = object(current).map_err(AllowLock::reason)?;
    content.insert("join_rule".into(), json!(rule.name().ok_or(NOT_HERE)?));
    if !rule.through_spaces() {
        return Ok(Value::Object(content));
    }
    let mut entries = list(&content).map_err(AllowLock::reason)?.to_vec();
    entries.retain(|entry| {
        !member_of(entry).is_some_and(|id| remove.iter().any(|gone| gone == id.as_str()))
    });
    for id in add {
        let id = RoomId::parse(id).map_err(|_| "That is not a space's id.")?;
        if !entries
            .iter()
            .any(|entry| member_of(entry).as_ref() == Some(&id))
        {
            entries.push(json!({ "type": MEMBERSHIP, "room_id": id }));
        }
    }
    if entries.len() > MAX_ALLOW {
        return Err("Too many spaces for one room.");
    }
    if !entries.iter().any(|entry| member_of(entry).is_some()) {
        return Err(crate::manage::NO_SPACE_CHOSEN);
    }
    content.insert("allow".into(), Value::Array(entries));
    Ok(Value::Object(content))
}

/// The content of a state event of the room's, as the server has it now; `None` if there
/// is none.
async fn state_on_server(
    client: &Client,
    room: &Room,
    kind: StateEventType,
    limit: Duration,
    what: &'static str,
) -> Result<Option<String>, String> {
    let request =
        get_state_event_for_key::v3::Request::new(room.room_id().to_owned(), kind, String::new());
    match rt::timeout(limit, client.send(request)).await {
        Ok(Ok(response)) => Ok(Some(response.event_or_content.get().to_owned())),
        Ok(Err(err)) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => {
            Ok(None)
        }
        Ok(Err(err)) => Err(failed(what, &err.into())),
        Err(_) => Err(late(what)),
    }
}

fn late(what: &'static str) -> String {
    tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not {what}");
    format!("Could not {what}: {}", requests::TOO_SLOW)
}

/// Changes the join rule. The one the server has now is what is changed, not the one the
/// view showed: what others added to it meanwhile, or the store does not have yet, stays.
pub(super) async fn set_join_rule(
    client: &Client,
    room: &Room,
    rule: RoomJoinRule,
    add: &[String],
    remove: &[String],
) -> Result<(), String> {
    const WHAT: &str = "update who can join";
    let kind = StateEventType::RoomJoinRules;
    let current = state_on_server(client, room, kind, ASK_TIMEOUT, WHAT).await?;
    let content = edited(current.as_deref().unwrap_or("{}"), rule, add, remove)?;
    room.send_state_event_raw("m.room.join_rules", "", content)
        .await
        .map(|_| ())
        .map_err(|err| failed(WHAT, &err))
}

pub(super) async fn set_guest_access(room: &Room, access: RoomGuestAccess) -> Result<(), String> {
    let access = access
        .to_ruma()
        .ok_or_else(|| "That guest access cannot be selected.".to_owned())?;
    room.send_state_event(RoomGuestAccessEventContent::new(access))
        .await
        .map(|_| ())
        .map_err(|err| failed("update guest access", &err))
}

/// Puts the room into the homeserver's public directory, or takes it out. Who may do so
/// is the server's own business: its answer is what the user gets to see.
pub(super) async fn set_listed(room: &Room, listed: bool) -> Result<(), String> {
    let (visibility, what) = if listed {
        (Visibility::Public, "list this in the public directory")
    } else {
        (Visibility::Private, "take this off the public directory")
    };
    room.privacy_settings()
        .update_room_visibility(visibility)
        .await
        .map_err(|err| failed(what, &err))
}

async fn listed(room: &Room, limit: Duration) -> Result<bool, String> {
    const WHAT: &str = "look this up in the public directory";
    match rt::timeout(limit, room.privacy_settings().get_room_visibility()).await {
        Ok(Ok(Visibility::Public)) => Ok(true),
        Ok(Ok(Visibility::Private)) => Ok(false),
        // A visibility of the server's own: not one to be changed blindly.
        Ok(Ok(_)) => {
            Err("The server's answer about its public directory is not known here.".into())
        }
        Ok(Err(err)) => Err(failed(WHAT, &err)),
        Err(_) => Err(late(WHAT)),
    }
}

/// Guest access as the server has it: the sync does not ask for this event, so the store
/// cannot tell a room that forbids guests from one it knows nothing about.
async fn guests(client: &Client, room: &Room, limit: Duration) -> Result<RoomGuestAccess, String> {
    let kind = StateEventType::RoomGuestAccess;
    let content = state_on_server(client, room, kind, limit, "read guest access").await?;
    Ok(content.map_or_else(RoomGuestAccess::default, |content| {
        RoomGuestAccess::from_content(&content).unwrap_or(RoomGuestAccess::Custom)
    }))
}

/// What only the server knows, both asked at once, each for `limit` at most.
async fn ask(
    client: &Client,
    room: &Room,
    limit: Duration,
) -> (Result<bool, String>, Result<RoomGuestAccess, String>) {
    futures::join!(listed(room, limit), guests(client, room, limit))
}

/// Answers [`super::manage::ManageCmd::Access`].
pub(super) async fn answer(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    request: u64,
    room_id: String,
) {
    let (listed, guests) = match room(&client, &room_id) {
        Ok(room) => ask(&client, &room, ASK_TIMEOUT).await,
        Err(err) => (Err(err.clone()), Err(err)),
    };
    let _ = events.send(MatrixEvent::Manage(ManageEvent::Access {
        request,
        room_id,
        listed,
        guests,
    }));
}

#[cfg(test)]
mod tests {
    use super::super::spaces::fake;
    use super::*;

    const ROOM: &str = "!room:localhost";

    fn member(id: &str) -> Value {
        json!({ "type": MEMBERSHIP, "room_id": id })
    }

    /// A join rule as the store has it.
    fn event(content: &Value) -> String {
        json!({ "type": "m.room.join_rules", "content": content }).to_string()
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn the_later_join_rules_come_with_the_room_versions_ruma_says() {
        let of = |version: &str| {
            let rules = KnownRules::of(&RoomVersionId::try_from(version).unwrap())?;
            Some((rules.knock, rules.restricted, rules.knock_restricted))
        };
        assert_eq!(of("1"), Some((false, false, false)));
        // The words "needs room version 7 or newer", "8 or newer" and "10 or newer" depend
        // on these.
        assert_eq!(of("6"), Some((false, false, false)));
        assert_eq!(of("7"), Some((true, false, false)));
        assert_eq!(of("8"), Some((true, true, false)));
        assert_eq!(of("9"), Some((true, true, false)));
        assert_eq!(of("10"), Some((true, true, true)));
        assert_eq!(of("12"), Some((true, true, true)));
        assert_eq!(of("org.example.custom"), None);
    }

    #[test]
    fn the_spaces_of_a_join_rule_are_read_once_each_and_the_rest_is_counted() {
        let content = json!({ "join_rule": "restricted", "allow": [
            member("!joined:example.org"),
            { "type": "org.example.paid", "room_id": "!paid:example.org" },
            member("!elsewhere:example.org"),
            member("!joined:example.org"),
            member("not a room id"),
            { "type": MEMBERSHIP },
            "nonsense",
        ] });
        let allow = read(&event(&content), |id| {
            (id == "!joined:example.org").then(|| "Cheese".to_owned())
        });
        assert_eq!(
            allow.spaces,
            [
                AllowedSpace {
                    id: "!joined:example.org".into(),
                    name: Some("Cheese".into()),
                },
                AllowedSpace {
                    id: "!elsewhere:example.org".into(),
                    name: None,
                },
            ]
        );
        assert_eq!((allow.others, allow.locked), (4, None));
        // Nothing of it in a log but counts.
        let debug = format!("{allow:?} {:?}", allow.spaces);
        for secret in ["example.org", "Cheese"] {
            assert!(!debug.contains(secret), "{debug}");
        }
        // A rule without a list has none.
        let plain = read(&event(&json!({ "join_rule": "invite" })), |_| None);
        assert_eq!(plain, RoomAllow::default());
    }

    #[test]
    fn a_list_that_is_too_long_or_not_one_is_left_alone() {
        let spaces =
            |n: usize| -> Vec<Value> { (0..n).map(|n| member(&format!("!s{n}:x"))).collect() };
        let rule = |allow: Value| json!({ "join_rule": "restricted", "allow": allow });
        let read = |content: &Value| read(&event(content), |_| None);

        let full = rule(spaces(MAX_ALLOW).into());
        assert_eq!(read(&full).locked, None);
        assert_eq!(read(&full).spaces.len(), MAX_ALLOW);
        let long = rule(spaces(MAX_ALLOW + 1).into());
        let odd = rule(json!({ "not": "a list" }));
        for (content, lock) in [(&long, AllowLock::TooLong), (&odd, AllowLock::Unreadable)] {
            // Nothing is shown of it, and nothing is made of what is there.
            let allow = read(content);
            assert_eq!(allow.locked, Some(lock));
            assert!(allow.spaces.is_empty());
            for rule in [RoomJoinRule::Restricted, RoomJoinRule::KnockRestricted] {
                assert_eq!(
                    edited(&content.to_string(), rule, &strings(&["!new:x"]), &[]),
                    Err(lock.reason())
                );
            }
            // A plain rule does not need the list: it is changed, and the list stays.
            let plain = edited(&content.to_string(), RoomJoinRule::Invite, &[], &[]).unwrap();
            assert_eq!(plain["join_rule"], "invite");
            assert_eq!(plain["allow"], content["allow"]);
        }
        // Nor does a full list take another one.
        assert!(
            edited(
                &full.to_string(),
                RoomJoinRule::Restricted,
                &strings(&["!new:x"]),
                &[]
            )
            .is_err()
        );
        // An entry of a size no event has is not looked into at all.
        let huge = rule(json!([{ "type": "x".repeat(MAX_JSON) }]));
        assert_eq!(read(&huge).locked, Some(AllowLock::TooLong));
    }

    #[test]
    fn what_is_not_understood_in_a_join_rule_stays_when_it_is_changed() {
        let paid = json!({ "type": "org.example.paid", "level": 3 });
        let broken = json!({ "type": MEMBERSHIP, "room": "no id" });
        let mut with_via = member("!a:x");
        with_via["via"] = json!(["x", "y"]);
        let content = json!({
            "join_rule": "restricted",
            "allow": [paid, with_via, "nonsense", member("!b:x"), broken, member("!b:x")],
            "org.example.note": { "by": "someone" },
        })
        .to_string();
        // One space more, one less (however often it is there), and a rule of its own.
        assert_eq!(
            edited(
                &content,
                RoomJoinRule::KnockRestricted,
                &strings(&["!c:x", "!a:x"]),
                &strings(&["!b:x"]),
            )
            .unwrap(),
            json!({
                "join_rule": "knock_restricted",
                "allow": [paid, with_via, "nonsense", broken, member("!c:x")],
                "org.example.note": { "by": "someone" },
            })
        );
        // Also under a rule that has no use for the list: it is there when the room goes
        // back to it.
        let public = edited(&content, RoomJoinRule::Public, &[], &[]).unwrap();
        assert_eq!(public["join_rule"], "public");
        assert_eq!(public["allow"].as_array().unwrap().len(), 6);
        assert_eq!(public["org.example.note"]["by"], "someone");
    }

    #[test]
    fn a_rule_with_spaces_names_at_least_one() {
        let content = json!({
            "join_rule": "restricted",
            "allow": [member("!a:x"), { "type": "org.example.paid" }],
        })
        .to_string();
        assert_eq!(
            edited(&content, RoomJoinRule::Restricted, &[], &strings(&["!a:x"])),
            Err(crate::manage::NO_SPACE_CHOSEN)
        );
        assert_eq!(
            edited("{}", RoomJoinRule::KnockRestricted, &[], &[]),
            Err(crate::manage::NO_SPACE_CHOSEN)
        );
        assert!(
            edited(
                "{}",
                RoomJoinRule::Restricted,
                &strings(&["not an id"]),
                &[]
            )
            .is_err()
        );
        // Nor are the rules set that this client only shows.
        for rule in [RoomJoinRule::Private, RoomJoinRule::Custom] {
            assert!(edited("{}", rule, &[], &[]).is_err());
        }
    }

    #[test]
    fn guest_access_is_read_from_what_the_room_says() {
        let read = RoomGuestAccess::from_content;
        assert_eq!(
            read(r#"{"guest_access":"can_join"}"#),
            Some(RoomGuestAccess::CanJoin)
        );
        assert_eq!(
            read(r#"{"guest_access":"forbidden"}"#),
            Some(RoomGuestAccess::Forbidden)
        );
        // Redacted: as if it had never been said.
        assert_eq!(read("{}"), Some(RoomGuestAccess::Forbidden));
        for odd in [r#"{"guest_access":"on sundays"}"#, r#"{"guest_access":7}"#] {
            assert_eq!(read(odd), Some(RoomGuestAccess::Custom), "{odd}");
        }
        assert_eq!(read("[]"), None);
        // One byte more than is looked at, and one that just fits.
        let long = |len: usize| {
            let (start, end) = (r#"{"guest_access":"can_join","x":""#, r#""}"#);
            format!("{start}{}{end}", "x".repeat(len - start.len() - end.len()))
        };
        assert_eq!(read(&long(MAX_JSON)), Some(RoomGuestAccess::CanJoin));
        assert_eq!(read(&long(MAX_JSON + 1)), None);
    }

    /// The room of a client whose server first asks `answer`.
    async fn room_on(
        answer: impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static,
    ) -> (fake::Server, Client, Room) {
        let server = fake::Server::answering(
            json!({ "join": { ROOM: fake::joined(false, Vec::new()) } }),
            Box::new(answer),
        )
        .await;
        let client = fake::client(&server).await;
        let room = room(&client, ROOM).unwrap();
        (server, client, room)
    }

    fn missing() -> fake::Reply {
        fake::Reply::Status(
            404,
            json!({ "errcode": "M_NOT_FOUND", "error": "Event not found." }).to_string(),
        )
    }

    /// Whether `request` reads this state of the room's.
    fn reads(request: &fake::Request, kind: &str) -> bool {
        request.method == "GET" && request.path.contains(&format!("/state/{kind}"))
    }

    #[tokio::test]
    async fn a_join_rule_is_changed_from_what_the_server_has_not_from_what_was_shown() {
        // Changed by someone else since the last sync, which knew of no list.
        let (server, client, room) = room_on(|request| {
            reads(request, "m.room.join_rules").then(|| {
                fake::Reply::Json(
                    json!({
                        "join_rule": "restricted",
                        "allow": [{ "type": "org.example.paid" }, member("!theirs:x")],
                    })
                    .to_string(),
                )
            })
        })
        .await;
        set_join_rule(
            &client,
            &room,
            RoomJoinRule::Restricted,
            &strings(&["!ours:x"]),
            &[],
        )
        .await
        .unwrap();
        let sent = server.sent_state(ROOM);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "m.room.join_rules");
        assert_eq!(sent[0].1, "");
        assert_eq!(
            sent[0].2,
            json!({
                "join_rule": "restricted",
                "allow": [{ "type": "org.example.paid" }, member("!theirs:x"), member("!ours:x")],
            })
        );
    }

    #[tokio::test]
    async fn a_join_rule_that_cannot_be_read_is_not_replaced() {
        let (server, client, room) = room_on(|request| {
            reads(request, "m.room.join_rules")
                .then(|| fake::Reply::Status(502, "bad gateway".into()))
        })
        .await;
        let add = strings(&["!ours:x"]);
        let result = set_join_rule(&client, &room, RoomJoinRule::Restricted, &add, &[]).await;
        assert!(
            result
                .unwrap_err()
                .starts_with("Could not update who can join")
        );
        assert!(server.sent_state(ROOM).is_empty());

        // None at all is another matter: the first one is made.
        let (server, client, room) =
            room_on(|request| reads(request, "m.room.join_rules").then(missing)).await;
        set_join_rule(&client, &room, RoomJoinRule::Restricted, &add, &[])
            .await
            .unwrap();
        assert_eq!(
            server.sent_state(ROOM)[0].2,
            json!({ "join_rule": "restricted", "allow": [member("!ours:x")] })
        );
    }

    #[tokio::test]
    async fn the_directory_and_guest_access_are_as_the_server_says() {
        let limit = Duration::from_secs(10);
        let (_server, client, room) = room_on(|request| {
            if request.path.contains("/directory/list/room/") {
                Some(fake::Reply::Json(r#"{"visibility":"public"}"#.into()))
            } else if reads(request, "m.room.guest_access") {
                Some(fake::Reply::Json(r#"{"guest_access":"can_join"}"#.into()))
            } else {
                None
            }
        })
        .await;
        assert_eq!(
            ask(&client, &room, limit).await,
            (Ok(true), Ok(RoomGuestAccess::CanJoin))
        );

        // A room that never said anything about guests forbids them.
        let (_server, client, room) = room_on(|request| {
            if request.path.contains("/directory/list/room/") {
                Some(fake::Reply::Json(r#"{"visibility":"private"}"#.into()))
            } else {
                reads(request, "m.room.guest_access").then(missing)
            }
        })
        .await;
        assert_eq!(
            ask(&client, &room, limit).await,
            (Ok(false), Ok(RoomGuestAccess::Forbidden))
        );
    }

    #[tokio::test]
    async fn a_server_that_does_not_say_is_not_waited_for_and_costs_only_its_own_answer() {
        let (_server, client, room) = room_on(|request| {
            if request.path.contains("/directory/list/room/") {
                Some(fake::Reply::Never)
            } else {
                reads(request, "m.room.guest_access").then(missing)
            }
        })
        .await;
        let (listed, guests) = tokio::time::timeout(
            Duration::from_secs(20),
            ask(&client, &room, Duration::from_millis(500)),
        )
        .await
        .expect("waited for ever");
        assert_eq!(
            listed,
            Err(
                "Could not look this up in the public directory: the server did not answer in time"
                    .to_owned()
            )
        );
        assert_eq!(guests, Ok(RoomGuestAccess::Forbidden));
    }

    #[tokio::test]
    async fn a_server_that_refuses_to_list_a_room_is_quoted_and_the_change_not_made() {
        let (server, _client, room) = room_on(|request| {
            (request.method == "PUT" && request.path.contains("/directory/list/room/")).then(|| {
                fake::Reply::Status(
                    403,
                    json!({ "errcode": "M_FORBIDDEN", "error": "Ask a moderator." }).to_string(),
                )
            })
        })
        .await;
        assert_eq!(
            set_listed(&room, true).await,
            Err(
                "Could not list this in the public directory: not allowed (Ask a moderator.)"
                    .to_owned()
            )
        );
        let bodies = |server: &fake::Server| -> Vec<Value> {
            server
                .requests()
                .iter()
                .filter(|r| r.method == "PUT" && r.path.contains("/directory/list/room/"))
                .map(|r| serde_json::from_str(&r.body).unwrap())
                .collect()
        };
        assert_eq!(bodies(&server), [json!({ "visibility": "public" })]);
        assert!(set_listed(&room, false).await.is_err());
        assert_eq!(bodies(&server)[1], json!({ "visibility": "private" }));
    }

    #[tokio::test]
    async fn guest_access_is_sent_as_the_rooms_state() {
        let (server, _client, room) = room_on(|_| None).await;
        set_guest_access(&room, RoomGuestAccess::CanJoin)
            .await
            .unwrap();
        set_guest_access(&room, RoomGuestAccess::Forbidden)
            .await
            .unwrap();
        assert!(
            set_guest_access(&room, RoomGuestAccess::Custom)
                .await
                .is_err()
        );
        let sent: Vec<_> = server
            .sent_state(ROOM)
            .into_iter()
            .map(|(kind, _, content)| (kind, content))
            .collect();
        assert_eq!(
            sent,
            [
                (
                    "m.room.guest_access".to_owned(),
                    json!({ "guest_access": "can_join" })
                ),
                (
                    "m.room.guest_access".to_owned(),
                    json!({ "guest_access": "forbidden" })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn the_spaces_of_a_join_rule_are_named_only_where_the_user_is_in_them() {
        let rule = json!({ "join_rule": "restricted", "allow": [
            member("!in:localhost"),
            member("!gone:localhost"),
            member("!left:localhost"),
            member("!never:localhost"),
        ] });
        let named = |name: &str| {
            fake::joined(
                true,
                vec![fake::state("m.room.name", "", json!({ "name": name }))],
            )
        };
        let server = fake::Server::start(json!({
            "join": {
                ROOM: fake::joined(false, vec![fake::state("m.room.join_rules", "", rule)]),
                "!in:localhost": named("Cheese\u{202e} lovers"),
                "!gone:localhost": named("Left just now"),
            },
            "leave": { "!left:localhost": fake::left(true) },
        }))
        .await;
        let client = fake::client(&server).await;
        let left = super::super::left::LeftRooms::default();
        left.mark(<&RoomId>::try_from("!gone:localhost").unwrap());
        let allow = allowed(&client, &room(&client, ROOM).unwrap(), &left).await;
        let names: Vec<_> = allow.spaces.iter().map(|s| s.name.as_deref()).collect();
        assert_eq!(names, [Some("Cheese lovers"), None, None, None]);
        assert_eq!((allow.others, allow.locked), (0, None));
    }
}
