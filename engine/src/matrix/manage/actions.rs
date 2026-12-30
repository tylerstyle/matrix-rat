//! The steps behind the commands: joining, upgrading, making and leaving a room, a direct chat
//! with somebody, a room's addresses, and how loud a room is.
//!
//! Which older rooms are left along with one is in `leaving.rs`.

use super::details::NotifyLevel;
use super::{Failed, STEPS, UPGRADE_TIMEOUT, VIA_MAX, failed, leaving, room};
use crate::matrix::invited;
use crate::matrix::own_lists::DirectChats;
use crate::matrix::requests::{self, STEP};
use crate::rt;
use crate::text::{sanitize, sanitize_line};
use crate::way_out::WayOut;
use matrix_sdk::config::RequestConfig;
use matrix_sdk::deserialized_responses::RawSyncOrStrippedState;
use matrix_sdk::notification_settings::{NotificationSettings, RoomNotificationMode};
use matrix_sdk::ruma::api::client::room::create_room::v3::{Request as CreateRequest, RoomPreset};
use matrix_sdk::ruma::api::client::room::upgrade_room::v3::Request as UpgradeRequest;
use matrix_sdk::ruma::events::direct::DirectUserIdentifier;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevels;
use matrix_sdk::ruma::events::room::tombstone::RoomTombstoneEventContent;
use matrix_sdk::ruma::events::{InitialStateEvent, StateEventType};
use matrix_sdk::ruma::{
    OwnedRoomAliasId, OwnedRoomOrAliasId, OwnedServerName, OwnedUserId, RoomAliasId, RoomId,
    RoomOrAliasId, RoomVersionId, ServerName, UserId,
};
use matrix_sdk::{Client, NotificationSettingsError, Room, RoomState};
use std::time::Duration;

/// Notification settings fail without saying why; none of it is worth quoting.
pub(super) fn explain_notify(err: &NotificationSettingsError) -> &'static str {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk NotificationSettingsError"
    )]
    match err {
        NotificationSettingsError::UnableToAddPushRule
        | NotificationSettingsError::UnableToRemovePushRule
        | NotificationSettingsError::UnableToUpdatePushRule
        | NotificationSettingsError::UnableToSavePushRules => {
            "the server did not take the change; try again in a moment"
        }
        _ => "this room's notification rules could not be read",
    }
}

/// Which step of a change of the notifications failed, for the log.
fn notify_step(err: &NotificationSettingsError) -> &'static str {
    match err {
        NotificationSettingsError::UnableToAddPushRule => "a rule was not added",
        NotificationSettingsError::UnableToRemovePushRule => "a rule was not removed",
        NotificationSettingsError::UnableToUpdatePushRule => "a rule was not changed",
        NotificationSettingsError::UnableToSavePushRules => "the rules were not saved",
        NotificationSettingsError::RuleNotFound(_) => "a rule was not found",
        NotificationSettingsError::InvalidParameter(_) => "a rule was not valid",
    }
}

pub(in crate::matrix) async fn join(
    client: &Client,
    left: &crate::matrix::left::LeftRooms,
    direct: &DirectChats,
    target: &str,
    via: &[String],
) -> Result<String, Failed> {
    let not_an_address = || "Could not join: that is not a room address.".to_owned();
    let target = RoomOrAliasId::parse(target).map_err(|_| not_an_address())?;
    let names = via_names(via);
    let mut via: Vec<OwnedServerName> = Vec::new();
    for name in names {
        if let Ok(server) = ServerName::parse(name) {
            via.push(server);
        }
    }
    // Where does it lead? A room we are in already is simply shown. (Not one left here,
    // which can look joined while it is not, see `crate::matrix::left`: that is joined for real.)
    let room_id = match <&RoomId>::try_from(&*target) {
        Ok(room_id) => room_id.to_owned(),
        Err(alias) => {
            let found = client
                .resolve_room_alias(alias)
                .await
                .map_err(|err| failed("join", &err.into()).could_not())?;
            for server in found.servers {
                if via.len() < VIA_MAX && !via.contains(&server) {
                    via.push(server);
                }
            }
            found.room_id
        }
    };
    if client
        .get_room(&room_id)
        .is_some_and(|room| room.state() == RoomState::Joined && !left.gone(&room))
    {
        return Ok(room_id.to_string());
    }
    if let Some(room) = client.get_room(&room_id) {
        invited::readable(&room, invited::PATIENCE).await;
    }
    let before = client.get_room(&room_id).map(|room| room.state());
    // By its id: the address has been looked up once already.
    let target: OwnedRoomOrAliasId = room_id.clone().into();
    let join = client.join_room_by_id_or_alias(&target, &via);
    let joined = direct.joining(client, &room_id, join).await;
    match joined.map_err(|not| not.first("join"))? {
        Ok(joined) => Ok(joined.room_id().to_string()),
        Err(err) => {
            let before = before.unwrap_or(RoomState::Left);
            let went_in = client
                .get_room(&room_id)
                .is_some_and(|room| crate::matrix::invite::went_in(before, &room, &err));
            if went_in {
                Ok(room_id.to_string())
            } else {
                Err(failed("join", &err))
            }
        }
    }
}

/// Joins the room that `room_id` continues in. The servers asked: that of whoever
/// closed the old room (the specification's advice: they made the new one), the new
/// room id's own, and the old room id's own (its people are likely there).
pub(super) async fn follow_tombstone(
    client: &Client,
    left: &crate::matrix::left::LeftRooms,
    direct: &DirectChats,
    room_id: &str,
) -> Result<String, Failed> {
    let room = room(client, room_id)?;
    let target = room
        .successor_room()
        .and_then(|successor| crate::manage::checked_room_id(successor.room_id.as_str()))
        .filter(|target| target != room_id)
        .ok_or_else(|| "This room does not name a room it continues in.".to_owned())?;
    let closer = match room
        .get_state_event_static::<RoomTombstoneEventContent>()
        .await
    {
        Ok(Some(RawSyncOrStrippedState::Sync(raw))) => {
            raw.get_field::<OwnedUserId>("sender").ok().flatten()
        }
        Ok(Some(RawSyncOrStrippedState::Stripped(_)) | None) | Err(_) => None,
    };
    let mut via = Vec::new();
    for server in [
        closer.and_then(|user| crate::manage::server_of_user(user.as_str())),
        crate::manage::server_of_room(&target),
        crate::manage::server_of_room(room_id),
    ]
    .into_iter()
    .flatten()
    {
        if !via.contains(&server) {
            via.push(server);
        }
    }
    join(client, left, direct, &target, &via).await
}

/// Upgrades `room_id` to the server's default room version; the id of the new room.
/// The server makes the new room, copies what matters of the old one's state into it
/// (name, topic, encryption, power levels…) and closes the old one with a tombstone.
/// Checked again here what the room info checked: rights, not closed already, and no
/// bridge (one still being looked up counts as one).
pub(super) async fn upgrade(
    client: &Client,
    bridges: &crate::matrix::bridge::BridgeStates,
    room_id: &str,
) -> Result<String, Failed> {
    let room = room(client, room_id)?;
    if room.state() != RoomState::Joined {
        return Err("Could not upgrade: you are not in this room.".into());
    }
    if room.is_tombstoned() {
        return Err(crate::manage::UPGRADED_ALREADY.into());
    }
    let levels = levels_or_why(room.power_levels().await)?;
    if !levels.user_can_send_state(room.own_user_id(), StateEventType::RoomTombstone) {
        return Err(crate::manage::NO_UPGRADE_RIGHTS.into());
    }
    let bridge = bridges.for_room(&room).await;
    if bridge.pending {
        return Err("Could not upgrade yet: still looking whether the room is bridged.".into());
    }
    if !bridge.bots.is_empty() || !bridge.networks.is_empty() {
        return Err(crate::manage::BRIDGED_NO_UPGRADE.into());
    }
    let version = suggested_version(client, STEP).await?;
    let request = UpgradeRequest::new(room.room_id().to_owned(), version);
    let config = RequestConfig::new()
        .disable_retry()
        .timeout(UPGRADE_TIMEOUT);
    // The browser's SDK does not apply a request's timeout: bounded here too.
    let response = rt::timeout(
        UPGRADE_TIMEOUT,
        client.send(request).with_request_config(config),
    )
    .await
    .map_err(|_| requests::unsure("the room was upgraded"))?
    .map_err(|err| failed("upgrade the room", &err.into()))?;
    Ok(response.replacement_room.to_string())
}

/// The room version the server suggests for new rooms, asked within `budget`: nothing
/// else bounds the request in the browser, and natively a 429 may ask for minutes.
async fn suggested_version(client: &Client, budget: Duration) -> Result<RoomVersionId, String> {
    let versions = rt::timeout(budget, client.homeserver_capabilities().room_versions())
        .await
        .map_err(|_| requests::late("upgrade the room"))?
        .map_err(|err| failed("upgrade the room", &err).could_not())?;
    Ok(versions.default)
}

/// The room's power levels as read from the store, or why they cannot be checked: in
/// words of ours while they have not arrived yet (the SDK says `InsufficientData`
/// until a sync brings the room's power levels and its creation), never the SDK's.
fn levels_or_why(
    read: Result<RoomPowerLevels, matrix_sdk_base::Error>,
) -> Result<RoomPowerLevels, String> {
    match read {
        Ok(levels) => Ok(levels),
        Err(matrix_sdk_base::Error::InsufficientData) => {
            Err(crate::manage::PERMISSIONS_NOT_YET.to_owned())
        }
        Err(err) => Err(failed("read the room's permissions", &err.into()).could_not()),
    }
}

/// The first few distinct names.
fn via_names(via: &[String]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for name in via {
        if names.len() < VIA_MAX && !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    names
}

/// The room of a direct chat, and whether it was made just now. Of a new one it is still to be found
/// out who is in it ([`crate::matrix::verify::know_member`]), or the first messages could go out
/// without a key for the other person.
pub(super) enum Chat {
    There(String),
    New(Room, OwnedUserId),
}

/// The direct chat with `user_id`; `None` if there is none and none was to be made.
pub(super) async fn direct_chat(
    client: &Client,
    left: &crate::matrix::left::LeftRooms,
    direct: &DirectChats,
    user_id: &str,
    create: bool,
) -> Result<Option<Chat>, Failed> {
    let user = UserId::parse(user_id)
        .map_err(|_| "Could not start the chat: that is not a user ID.".to_owned())?;
    if client.user_id() == Some(&*user) {
        return Err("That is your own user ID.".into());
    }
    // Not a chat left here: it can look joined while it is not (see `crate::matrix::left`), and
    // is kept out of the list, so opening it would wait for nothing. A new one is made.
    if let Some(existing) = client.get_dm_rooms(&user).find(|room| !left.gone(room)) {
        return Ok(Some(Chat::There(existing.room_id().to_string())));
    }
    // A chat they have invited us to is the chat with them as well: opening it (where
    // it can be accepted) beats making a second one. (An invitation is never gone: it
    // is news, even for a room that was left before.)
    for invited in client.invited_rooms() {
        let marked = invited
            .direct_targets()
            .contains(<&DirectUserIdentifier>::from(&*user));
        let from_them = invited.is_direct().await.unwrap_or(false)
            && invited
                .invite_details()
                .await
                .is_ok_and(|invite| invite.inviter_id == user);
        if marked || from_them {
            return Ok(Some(Chat::There(invited.room_id().to_string())));
        }
    }
    if !create {
        return Ok(None);
    }
    // Encrypted, marked as direct, and the other person is invited.
    let created = direct.start(client, &user).await;
    let created = created.map_err(|not| not.failed("start the chat"))?;
    Ok(Some(Chat::New(created, user)))
}

pub(super) async fn create(
    client: &Client,
    name: String,
    topic: Option<String>,
    alias: Option<String>,
    encrypted: bool,
) -> Result<String, Failed> {
    let mut request = CreateRequest::new();
    request.name = Some(sanitize_line(&name));
    request.topic = topic.map(|topic| sanitize(&topic));
    match alias {
        // Anyone may join by the address. Not listed in the server's directory:
        // publishing a room there is a decision of its own.
        Some(alias) => {
            request.preset = Some(RoomPreset::PublicChat);
            request.room_alias_name = Some(alias);
        }
        None => {
            request.preset = Some(RoomPreset::PrivateChat);
            if encrypted {
                request.initial_state = vec![
                    InitialStateEvent::with_empty_state_key(
                        RoomEncryptionEventContent::with_recommended_defaults(),
                    )
                    .to_raw_any(),
                ];
            }
        }
    }
    let created = client
        .create_room(request)
        .await
        .map_err(|err| failed("create the room", &err))?;
    Ok(created.room_id().to_string())
}

/// A room that was left, and the older ones that are to go along with it.
pub(super) struct JustLeft {
    room: Room,
    older: Vec<Room>,
}

/// Leaves the room. That is what the user is told: whatever becomes of the rest
/// ([`after_leaving`]) gets a line in the log.
pub(super) async fn leave(
    client: &Client,
    leaving: &leaving::Leaving,
    room_id: &str,
    way: WayOut,
) -> Result<JustLeft, Failed> {
    let room = room(client, room_id)?;
    let older = leaving::older_rooms(&room);
    leaving.leave(&room, way).await?;
    Ok(JustLeft { room, older })
}

/// Has the older rooms go along with the one that was left, and forgets all of them.
pub(super) async fn after_leaving(
    client: &Client,
    direct: &DirectChats,
    leaving: &leaving::Leaving,
    JustLeft { room, older }: JustLeft,
) {
    let along = async {
        for older in &older {
            match leaving.leave(older, WayOut::Leave).await {
                Ok(()) => cleanup_left_room(client, direct, older).await,
                Err(_) => tracing::warn!("an older room did not go along with the one left"),
            }
        }
    };
    let ((), along) = tokio::join!(
        cleanup_left_room(client, direct, &room),
        rt::timeout(STEPS, along),
    );
    if along.is_err() {
        tracing::warn!(why = %crate::logsafe::TIMED_OUT, "not all older rooms went along with the one left");
    }
}

/// Forgets a room that was left, here and on the server.
async fn cleanup_left_room(client: &Client, direct: &DirectChats, room: &Room) {
    // Forgetting does not remove the room's unsent text from the store. The UI asks
    // for that (with the threads it knows) when the room leaves its list; the room's
    // own draft goes here already, while there still is a room to ask.
    if matches!(room.state(), RoomState::Left | RoomState::Banned)
        && let Err(err) = room.clear_composer_draft(None).await
    {
        tracing::warn!(
            why = %crate::logsafe::kind(&err),
            "could not remove the draft of a room after leaving"
        );
    }
    // Clear the room's event cache while it still exists in `base_client`: calling
    // `room.forget()` first drops it from `base_client`, causing `event_cache().forget_room()`
    // inside `room.forget()` to fail with `ClientDropped` and leave a stale cache entry
    // that breaks later `clear_all_rooms()` calls on ignore/unignore.
    if matches!(room.state(), RoomState::Left | RoomState::Banned) {
        if let Some(cache) = crate::matrix::cache::of(client) {
            let _ = cache.forget_room(room.room_id()).await;
        }
        if let Err(why) = direct.forget(room).await {
            tracing::warn!(%why, "could not forget the room after leaving");
        }
    }
}

pub(super) async fn with_member<F>(
    client: &Client,
    room_id: &str,
    user_id: &str,
    what: &'static str,
    work: F,
) -> Result<(), Failed>
where
    F: AsyncFnOnce(&Room, &UserId) -> matrix_sdk::Result<()>,
{
    let room = room(client, room_id)?;
    let user =
        UserId::parse(user_id).map_err(|_| format!("Could not {what}: that is not a user ID."))?;
    work(&room, &user).await.map_err(|err| failed(what, &err))
}

/// A room's notification level, read from the session's own view of the push rules.
///
/// The SDK's `Room::notification_mode` reads the rules as the last sync stored them.
/// A change made here is known to `settings` at once, but reaches the store only when
/// the server sends the rules back, which can take a while (and against one server did
/// not happen within a minute): a room just muted would go on showing as not muted.
///
/// Whether the room is encrypted (the account's defaults can differ for such rooms) is
/// what the store has: the room list asks this of every room, every time it is made,
/// and must not wait for the server. The sync brings every room's encryption along; a
/// room it has not told of yet counts as encrypted until it does, as the room list
/// shows it.
pub(in crate::matrix) async fn notification_mode(
    settings: &NotificationSettings,
    room: &Room,
) -> Option<RoomNotificationMode> {
    let encrypted = !matches!(
        room.encryption_state(),
        matrix_sdk::EncryptionState::NotEncrypted
    );
    notification_mode_as(settings, room, Some(encrypted)).await
}

/// [`notification_mode`] for a room that `encrypted` says is encrypted or not (`None`:
/// not known, and then only a level chosen for the room itself is known).
pub(super) async fn notification_mode_as(
    settings: &NotificationSettings,
    room: &Room,
    encrypted: Option<bool>,
) -> Option<RoomNotificationMode> {
    if room.state() != RoomState::Joined {
        return None;
    }
    if let Some(chosen) = settings
        .get_user_defined_room_notification_mode(room.room_id())
        .await
    {
        return Some(chosen);
    }
    // Not chosen for this room: what the account's defaults say for a room of its kind
    // (for these rules a chat between exactly two people is one-to-one).
    let encrypted = encrypted?;
    let one_to_one = room.active_members_count() == 2;
    Some(
        settings
            .get_default_room_notification_mode(encrypted.into(), one_to_one.into())
            .await,
    )
}

/// When the SDK gives up a request that nobody answers: in the browser never.
#[cfg(not(target_family = "wasm"))]
const SDK_GIVES_UP: Option<Duration> = Some(STEP);

#[cfg(target_family = "wasm")]
const SDK_GIVES_UP: Option<Duration> = None;

/// What comes of `change`, and whether that is because the SDK gave a request up, for errors
/// that do not say why a request failed: one that nobody answered takes all the time that the
/// SDK gives it (`gives_up`), and a refusal is there long before. Where it has no end of its
/// own, whatever comes is an answer, however late.
async fn noting_time<T>(change: impl Future<Output = T>, gives_up: Option<Duration>) -> (T, bool) {
    let Some(gives_up) = gives_up else {
        return (change.await, false);
    };
    let mut change = std::pin::pin!(change);
    let soon = gives_up.saturating_sub(Duration::from_secs(1));
    match rt::timeout(soon, &mut change).await {
        Ok(changed) => (changed, false),
        Err(_) => (change.await, true),
    }
}

pub(super) async fn set_notify(
    settings: &NotificationSettings,
    client: &Client,
    room_id: &str,
    level: NotifyLevel,
) -> Result<(), Failed> {
    let room = room(client, room_id)?;
    let mode = match level {
        NotifyLevel::All => RoomNotificationMode::AllMessages,
        NotifyLevel::Mentions => RoomNotificationMode::MentionsAndKeywordsOnly,
        NotifyLevel::Mute => RoomNotificationMode::Mute,
    };
    let change = settings.set_room_notification_mode(room.room_id(), mode);
    let (changed, timed_out) = noting_time(change, SDK_GIVES_UP).await;
    changed.map_err(|err| {
        let why = if timed_out {
            crate::logsafe::TIMED_OUT
        } else {
            crate::logsafe::Why::Word(notify_step(&err))
        };
        tracing::warn!(%why, "could not change the room's notifications");
        Failed {
            text: format!(
                "Could not change the notifications: {}",
                explain_notify(&err)
            ),
            timed_out,
        }
    })
}

pub(super) fn parse_local_alias(
    raw: &str,
    own_server: &ServerName,
) -> Result<OwnedRoomAliasId, String> {
    let cleaned = sanitize_line(raw).trim().to_owned();
    let alias = RoomAliasId::parse(&cleaned)
        .map_err(|_| "Enter a room address like #name:server.".to_owned())?;
    if alias.server_name() != own_server {
        return Err(format!(
            "Local addresses must use your homeserver (:{own_server})."
        ));
    }
    Ok(alias)
}

pub(super) fn parse_room_aliases(
    canonical: Option<String>,
    alt_aliases: Vec<String>,
) -> Result<(Option<OwnedRoomAliasId>, Vec<OwnedRoomAliasId>), String> {
    let main = match canonical.map(|s| sanitize_line(&s).trim().to_owned()) {
        Some(s) if !s.is_empty() => Some(
            RoomAliasId::parse(&s)
                .map_err(|_| "That main address is not a valid room address.".to_owned())?,
        ),
        _ => None,
    };
    let mut alts = Vec::new();
    for raw in alt_aliases {
        let cleaned = sanitize_line(&raw).trim().to_owned();
        if cleaned.is_empty() {
            continue;
        }
        let parsed = RoomAliasId::parse(&cleaned)
            .map_err(|_| "An alternate address is not a valid room address.".to_owned())?;
        if main.as_ref() != Some(&parsed) && !alts.contains(&parsed) {
            alts.push(parsed);
        }
    }
    Ok((main, alts))
}

#[cfg(test)]
mod tests;
