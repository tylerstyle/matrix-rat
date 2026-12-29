//! Room management: joining, creating, leaving, inviting, and the details of a room
//! (members, roles, what we may do there).

mod actions;
mod commands;
mod details;
mod leaving;
mod watching;
#[cfg(all(test, not(target_family = "wasm")))]
mod while_fenced;

use super::crypto_handle::CryptoHandle;
use super::direct::{Door, Unsaid};
use super::directory::map_room_state;
use super::invite::{Asked, Doubt, InviteFailed, PastMessages};
use super::own_lists::DirectChats;
use super::requests::{self, STEP};
use super::{MatrixEvent, on_server};
use crate::rt::{self, JoinHandle};
use crate::text::{sanitize, sanitize_line, truncate};
use crate::way_out::WayOut;
use actions::{
    create, direct_chat, follow_tombstone, leave, parse_local_alias, parse_room_aliases,
    set_notify, upgrade, with_member,
};
pub(super) use actions::{join, notification_mode};
pub use commands::{Change, ManageCmd, ManageEvent};
pub use details::{
    MemberRole, NotifyLevel, PermissionsEdit, RoomDetails, RoomHistory, RoomImagePackInfo,
    RoomJoinRule, RoomKnockRequest, RoomMember, RoomPermissions, RoomRetention,
};
use matrix_sdk::notification_settings::NotificationSettings;
use matrix_sdk::ruma::api::error::{ErrorBody, ErrorKind};
use matrix_sdk::ruma::{Int, OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, Room, SendOutsideWasm};
use matrix_sdk_ui::spaces::SpaceService;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
pub(super) use watching::{MemberStatus, build_member, emit_room_power, numeric_level, role};
use watching::{others_in, watch};

#[cfg(any(test, feature = "fuzzing"))]
pub use details::RoomSettingsPower;
#[cfg(test)]
use watching::head;

/// Above this many members, the list is asked for again at most this often while the
/// room info is open: the request is a big one.
const LARGE_ROOM: u64 = 1000;
const LARGE_ROOM_REFETCH: Duration = Duration::from_secs(60);
/// Rooms with more members than this are not asked for their complete list at all;
/// the view shows the members known here and says so.
const MAX_MEMBERS: u64 = 20_000;
/// Why a room does not become a direct chat in which there is nobody else, not even invited.
const ALONE: &str = "Nobody else is in this room: it cannot be a direct chat.";
/// How long the server gets to send a member list.
const MEMBERS_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest piece of a server's own words that is passed on to the user.
const SERVER_TEXT: usize = 160;
/// Servers named in a join request; more only make it longer.
const VIA_MAX: usize = 5;
/// How long the server gets to make the new room of an upgrade: it copies the old
/// room's state over, which takes a while in a big room. Asked once, never again on its
/// own: a second request would make a second new room.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a command that may rightly take long gets in all: joining, making or leaving a
/// room, a picture to upload, an upgrade (the suggested version, then [`UPGRADE_TIMEOUT`]).
/// No other one gets more. The browser's SDK bounds no request at all, and natively a 429
/// may ask for minutes.
pub(super) const TASK_BUDGET: Duration = Duration::from_secs(180);
/// How long a change gets that is several requests in a row.
pub(super) const STEPS: Duration = STEP.saturating_mul(2);

/// How long a command may take in all, and what the user is told after that.
#[derive(Clone, Copy)]
pub(super) struct Limit {
    time: Duration,
    /// Of a change, what the server may have done all the same, as in "It is not known
    /// whether the room was renamed".
    done: Option<&'static str>,
}

impl Limit {
    /// For a command that only asks.
    const fn asks(time: Duration) -> Self {
        Self { time, done: None }
    }

    /// For one that changes something on the server.
    pub(super) const fn changes(time: Duration, done: &'static str) -> Self {
        Self {
            time,
            done: Some(done),
        }
    }

    /// Why the command `failed`, for the user. The SDK gives one request less time than
    /// some commands get: after a change that ran out of that, too, nobody knows whether it
    /// was made.
    pub(super) fn told(self, failed: Failed) -> String {
        match self.done {
            Some(done) => failed.or_done(done),
            None => failed.could_not(),
        }
    }
}

pub struct Manager {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    /// Keeps the open room info view current.
    watcher: Option<JoinHandle<()>>,
    /// Wakes the open room info watcher after local moderation or membership changes.
    refresh: Arc<Refresh>,
    own_room_names: super::people::OwnRoomNames,
    people_poke: Arc<Notify>,
    own_refresh: Arc<watch::Sender<u64>>,
    /// Rooms left in this session (see [`super::left`]).
    left: super::left::LeftRooms,
    /// The way to the SDK's own note of the rooms, for one that is left.
    crypto: CryptoHandle,
    /// The session's view of the push rules, which knows a change made here at once.
    notify: NotificationSettings,
    direct_chats: DirectChats,
    /// Changes to a room's levels, one at a time.
    level_turns: super::levels::Turns,
    /// Has the session make the room list again.
    relist: Arc<Notify>,
    /// Tracks the session's space hierarchy for joined ancestor lookup.
    space_service: Arc<SpaceService>,
    /// What is known of the rooms' bridges: a bridged room is not upgraded from here.
    bridges: super::bridge::BridgeStates,
    /// For the sake of the write fence, where something is asked that the SDK writes down.
    door: Door,
    /// The commands still running (see `handle`). They hold the session's client: given
    /// up with the session (see `stop`).
    tasks: rt::JoinSet<()>,
    /// [`TASK_BUDGET`]; shorter in tests.
    task_budget: Duration,
}

/// Wakes the open room info watcher when the watched room changes.
pub struct Refresh {
    tx: watch::Sender<u64>,
    watched: std::sync::Mutex<Option<String>>,
}

impl Refresh {
    fn new() -> Self {
        let (tx, _) = watch::channel(0u64);
        Self {
            tx,
            watched: std::sync::Mutex::new(None),
        }
    }

    fn watch(&self, room_id: &str) -> watch::Receiver<u64> {
        let mut watched = self.watched.lock().unwrap_or_else(|e| e.into_inner());
        *watched = Some(room_id.to_owned());
        self.tx.subscribe()
    }

    fn clear(&self) {
        *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn bump(&self, room_id: &str) {
        let is_watched = self
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(room_id);
        if is_watched {
            self.tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    fn bump_watched(&self) {
        if self
            .watched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            self.tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

pub(super) fn bump_refresh(refresh: &Refresh, room_id: &str) {
    refresh.bump(room_id);
}

/// Asks the room watched, whichever it is, to look again.
pub(super) fn bump_watched(refresh: &Refresh) {
    refresh.bump_watched();
}

impl Manager {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        own_room_names: super::people::OwnRoomNames,
        people_poke: Arc<Notify>,
        own_refresh: Arc<watch::Sender<u64>>,
        left: super::left::LeftRooms,
        notify: NotificationSettings,
        relist: Arc<Notify>,
        space_service: Arc<SpaceService>,
    ) -> Self {
        Self {
            client,
            events,
            watcher: None,
            refresh: Arc::new(Refresh::new()),
            own_room_names,
            people_poke,
            own_refresh,
            left,
            crypto: CryptoHandle::default(),
            notify,
            direct_chats: DirectChats::default(),
            level_turns: super::levels::Turns::default(),
            relist,
            space_service,
            bridges: super::bridge::BridgeStates::default(),
            door: Door::default(),
            tasks: rt::JoinSet::new(),
            task_budget: TASK_BUDGET,
        }
    }

    /// With what the whole session changes its direct chats by.
    pub(super) fn with_direct_chats(mut self, direct_chats: DirectChats) -> Self {
        self.direct_chats = direct_chats;
        self
    }

    /// With the way to what is inside the session's client.
    pub(super) fn with_crypto(mut self, crypto: CryptoHandle) -> Self {
        self.crypto = crypto;
        self
    }

    /// With the session's knowledge of bridges (the default knows only the store's).
    pub(super) fn with_bridges(mut self, bridges: super::bridge::BridgeStates) -> Self {
        self.bridges = bridges;
        self
    }

    /// With the session's door (the default never closes).
    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    pub fn refresh_signal(&self) -> Arc<Refresh> {
        self.refresh.clone()
    }

    /// At the end of the session: the room info view stops being kept current, and
    /// the commands still running are given up.
    pub fn stop(&mut self) {
        self.stop_info();
        self.tasks.abort_all();
    }

    /// The room info view is closed, or another is opened: it stops being kept current.
    /// What a command started on the server carries on.
    fn stop_info(&mut self) {
        self.refresh.clear();
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
    }

    /// Starts `work` among [`Self::tasks`] under `run_or_reply_on_panic` so a panic always
    /// delivers `fallback` (clearing modal `busy` state), as does work that runs out of its
    /// `limit`, saying so: the popup waiting for it would wait for ever on a request the
    /// browser never gives up.
    fn spawn_guarded_task(
        &mut self,
        label: &'static str,
        limit: Limit,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
        fallback: ManageEvent,
    ) {
        let time = limit.time.min(self.task_budget);
        self.spawn_guarded(label, Some(Limit { time, ..limit }), work, fallback);
    }

    /// [`Self::spawn_guarded_task`]; without a `limit`, for work that must not be cut off
    /// half-way and bounds itself.
    fn spawn_guarded(
        &mut self,
        label: &'static str,
        limit: Option<Limit>,
        work: impl std::future::Future<Output = ()> + SendOutsideWasm + 'static,
        fallback: ManageEvent,
    ) {
        while self.tasks.try_join_next().is_some() {}
        let events = self.events.clone();
        let events_late = self.events.clone();
        // Told once: either the work ran out of time or it panicked, never both.
        let fallback = Arc::new(std::sync::Mutex::new(Some(fallback)));
        let fallback_late = Arc::clone(&fallback);
        let bounded = async move {
            let Some(limit) = limit else {
                return work.await;
            };
            if rt::timeout(limit.time, work).await.is_err() {
                tracing::warn!(task = label, why = %crate::logsafe::TIMED_OUT, "room management gave up");
                if let Some(fallback) = crate::locks::lock_or_recover(&fallback_late).take() {
                    let _ = events_late.send(MatrixEvent::Manage(too_slow(fallback, limit.done)));
                }
            }
        };
        self.tasks.spawn(async move {
            crate::reply_guard::run_or_reply_on_panic(label, bounded, move || {
                if let Some(fallback) = crate::locks::lock_or_recover(&fallback).take() {
                    let _ = events.send(MatrixEvent::Manage(fallback));
                }
            })
            .await;
        });
    }

    /// Every command runs in a task of its own: none of them may hold up the session.
    pub fn handle(&mut self, command: ManageCmd) {
        tracing::debug!(command = command.name(), "room management");
        let client = self.client.clone();
        let events = self.events.clone();
        let emit = move |event: ManageEvent| {
            let _ = events.send(MatrixEvent::Manage(event));
        };
        match command {
            ManageCmd::Join {
                request,
                target,
                via,
            } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let limit = Limit::changes(TASK_BUDGET, "you joined the room");
                self.spawn_guarded_task(
                    "manage::join",
                    limit,
                    async move {
                        let result = join(&client, &left, &direct, &target, &via).await;
                        // Joined (again): no longer a room that was left.
                        if let Ok(room_id) = &result
                            && let Ok(room_id) = <&RoomId>::try_from(room_id.as_str())
                        {
                            left.clear(room_id);
                        }
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not join the room.".to_owned()),
                    },
                );
            }
            ManageCmd::FollowTombstone { request, room_id } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let limit = Limit::changes(TASK_BUDGET, "you joined the replacement room");
                self.spawn_guarded_task(
                    "manage::follow_tombstone",
                    limit,
                    async move {
                        let result = follow_tombstone(&client, &left, &direct, &room_id).await;
                        if let Ok(room_id) = &result
                            && let Ok(room_id) = <&RoomId>::try_from(room_id.as_str())
                        {
                            left.clear(room_id);
                        }
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not open the replacement room.".to_owned()),
                    },
                );
            }
            ManageCmd::Upgrade { request, room_id } => {
                let bridges = self.bridges.clone();
                let limit = Limit::changes(TASK_BUDGET, "the room was upgraded");
                self.spawn_guarded_task(
                    "manage::upgrade",
                    limit,
                    async move {
                        let result = upgrade(&client, &bridges, &room_id).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not upgrade the room.".to_owned()),
                    },
                );
            }
            ManageCmd::DirectChat {
                request,
                user_id,
                create,
            } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                let door = self.door.clone();
                let limit = if create {
                    Limit::changes(TASK_BUDGET, "the chat was started")
                } else {
                    Limit::asks(TASK_BUDGET)
                };
                self.spawn_guarded_task(
                    "manage::direct_chat",
                    limit,
                    async move {
                        let chat = direct_chat(&client, &left, &door, &direct, &user_id, create);
                        emit(match chat.await {
                            Ok(Some(room_id)) => ManageEvent::Opened {
                                request,
                                result: Ok(room_id),
                            },
                            Ok(None) => ManageEvent::NoDirectChat { request, user_id },
                            Err(err) => ManageEvent::Opened {
                                request,
                                result: Err(limit.told(err)),
                            },
                        });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not open the direct chat.".to_owned()),
                    },
                );
            }
            ManageCmd::Create {
                request,
                name,
                topic,
                alias,
                encrypted,
            } => {
                let limit = Limit::changes(TASK_BUDGET, "the room was created");
                self.spawn_guarded_task(
                    "manage::create",
                    limit,
                    async move {
                        let result = create(&client, name, topic, alias, encrypted).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Opened { request, result });
                    },
                    ManageEvent::Opened {
                        request,
                        result: Err("Could not create the room.".to_owned()),
                    },
                );
            }
            ManageCmd::Leave { room_id } => {
                let direct = self.direct_chats.clone();
                let leaving = leaving::Leaving {
                    crypto: self.crypto.clone(),
                    left: self.left.clone(),
                };
                let room_fail = room_id.clone();
                let there = RoomId::parse(&room_id).ok();
                let there = there.and_then(|room_id| client.get_room(&room_id));
                let way = WayOut::from(map_room_state(there.map(|room| room.state())));
                let limit = Limit::changes(TASK_BUDGET, way.unsure());
                self.spawn_guarded_task(
                    "manage::leave",
                    limit,
                    async move {
                        let result = leave(&client, &direct, &leaving, &room_id, way).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Left {
                            room_id,
                            way,
                            result,
                        });
                    },
                    ManageEvent::Left {
                        room_id: room_fail,
                        way,
                        result: Err(way.broke_off().to_owned()),
                    },
                );
            }
            ManageCmd::Preview {
                request,
                target,
                via,
            } => {
                let (left, door) = (self.left.clone(), self.door.clone());
                self.spawn_guarded_task(
                    "manage::preview",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let preview =
                            super::directory::fetch_preview(&client, &left, &door, &target, via);
                        let result = preview.await.map(Box::new);
                        emit(ManageEvent::Preview { request, result });
                    },
                    ManageEvent::Preview {
                        request,
                        result: Err("Could not load the room preview.".to_owned()),
                    },
                );
            }
            ManageCmd::Knock {
                request,
                target,
                via,
                reason,
            } => {
                let limit = Limit::changes(TASK_BUDGET, "the request to join went out");
                self.spawn_guarded_task(
                    "manage::knock",
                    limit,
                    async move {
                        let result = super::directory::knock(&client, &target, via, reason).await;
                        let result = result.map_err(|err| limit.told(err));
                        emit(ManageEvent::Knocked { request, result });
                    },
                    ManageEvent::Knocked {
                        request,
                        result: Err("Could not ask to join the room.".to_owned()),
                    },
                );
            }
            ManageCmd::Info { room_id } => {
                self.stop_info();
                // Left in this session: whatever is still known of it here is stale. (An
                // invitation or a knock since is news, and can be looked at.)
                let gone = <&RoomId>::try_from(room_id.as_str())
                    .ok()
                    .and_then(|id| client.get_room(id))
                    .is_some_and(|room| self.left.gone(&room));
                if gone {
                    emit(ManageEvent::Info {
                        room_id,
                        result: Err("You are not in this room any more.".to_owned()),
                    });
                    return;
                }
                // Subscribe before spawning so changes arriving during the initial
                // store read still mark this watcher's receiver dirty.
                let refresh = self.refresh.watch(&room_id);
                let own_room_names = self.own_room_names.clone();
                let events = self.events.clone();
                let events_fail = events.clone();
                let room_fail = room_id.clone();
                let notify = self.notify.clone();
                let left = self.left.clone();
                let space_service = self.space_service.clone();
                let door = self.door.clone();
                self.watcher = Some(rt::spawn(async move {
                    crate::reply_guard::run_or_reply_on_panic(
                        "manage::watch",
                        watch(
                            client,
                            room_id,
                            events,
                            refresh,
                            own_room_names,
                            notify,
                            left,
                            space_service,
                            door,
                        ),
                        move || {
                            let _ = events_fail.send(MatrixEvent::Manage(ManageEvent::Info {
                                room_id: room_fail,
                                result: Err(
                                    "Room details stopped updating unexpectedly.".to_owned()
                                ),
                            }));
                        },
                    )
                    .await;
                }));
            }
            ManageCmd::StopInfo => self.stop_info(),
            ManageCmd::PastMessages { request, room_id } => {
                let door = self.door.clone();
                self.spawn_guarded_task(
                    "manage::past_messages",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let past = match room(&client, &room_id) {
                            Ok(room) => super::invite::past_messages(&room, &door).await,
                            Err(_) => PastMessages::Unknown,
                        };
                        emit(ManageEvent::PastMessages { request, past });
                    },
                    ManageEvent::PastMessages {
                        request,
                        past: PastMessages::Unknown,
                    },
                );
            }
            ManageCmd::CheckPerson {
                request,
                room_id,
                user_id,
            } => {
                self.spawn_guarded_task(
                    "manage::check_person",
                    Limit::asks(TASK_BUDGET),
                    async move {
                        let doubt = match room(&client, &room_id) {
                            Ok(room) => super::invite::doubt(&room, &user_id).await,
                            Err(_) => Some(Doubt::Unchecked),
                        };
                        emit(ManageEvent::PersonChecked { request, doubt });
                    },
                    ManageEvent::PersonChecked {
                        request,
                        doubt: Some(Doubt::Unchecked),
                    },
                );
            }
            ManageCmd::Invite {
                request,
                room_id,
                user_id,
                share,
                despite,
            } => self.spawn_invitation(request, Change::Invite, room_id, user_id, share, despite),
            ManageCmd::Kick {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Kick),
                    user_id,
                    "remove",
                    Limit::changes(STEP, "they were removed"),
                    move |r, u| async move { r.kick_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::Ban {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Ban),
                    user_id,
                    "ban",
                    Limit::changes(STEP, "they were banned"),
                    move |r, u| async move { r.ban_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::Unban {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::Unban),
                    user_id,
                    "unban",
                    Limit::changes(STEP, "they were unbanned"),
                    move |r, u| async move { r.unban_user(&u, clean.as_deref()).await },
                );
            }
            // One click, so the room's own setting decides: who may read the past gets it,
            // which the line above the requests says before, and the answer after. Only where
            // there is something to say about the person does it stop to ask.
            ManageCmd::AcceptKnock {
                request,
                room_id,
                user_id,
                share,
                despite,
            } => self.spawn_invitation(
                request,
                Change::AcceptKnock,
                room_id,
                user_id,
                share,
                despite,
            ),
            ManageCmd::DeclineKnock {
                request,
                room_id,
                user_id,
            } => {
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::DeclineKnock),
                    user_id,
                    "decline that join request",
                    Limit::changes(STEP, "the request to join was declined"),
                    |r, u| async move { r.kick_user(&u, None).await },
                );
            }
            ManageCmd::BanKnock {
                request,
                room_id,
                user_id,
                reason,
            } => {
                let clean = clean_reason(reason.as_deref());
                self.spawn_member_action(
                    PersonStep::new(request, room_id, Change::BanKnock),
                    user_id,
                    "ban that user",
                    Limit::changes(STEP, "they were banned"),
                    move |r, u| async move { r.ban_user(&u, clean.as_deref()).await },
                );
            }
            ManageCmd::SetRole {
                request,
                room_id,
                user_id,
                level,
            } => {
                let refresh = self.refresh.clone();
                let events_tx = self.events.clone();
                let step = PersonStep::new(request, room_id, Change::SetRole);
                let failed = step
                    .clone()
                    .answer(Err("Could not change that member's role.".to_owned()));
                let limit = Limit::changes(STEPS, "the role was changed");
                let turns = self.level_turns.clone();
                self.spawn_guarded_task(
                    "manage::set_role",
                    limit,
                    async move {
                        let change = async {
                            let level = Int::new(level)
                                .ok_or("Could not change role: power level out of range.")?;
                            let room = room(&client, &step.room_id)?;
                            let user = UserId::parse(&user_id).map_err(
                                |_| "Could not change that member's role: that is not a user ID.",
                            )?;
                            super::levels::set_role(&room, &turns, &user, level).await?;
                            emit_room_power(&events_tx, &room).await;
                            bump_refresh(&refresh, &step.room_id);
                            Ok::<_, Failed>(())
                        };
                        let result = change.await.map_err(|err| limit.told(err));
                        emit(step.answer(result));
                    },
                    failed,
                );
            }
            ManageCmd::SetName { room_id, name } => {
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEP, "the room was renamed");
                self.spawn_guarded_task(
                    "manage::set_name",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => room
                                .set_name(sanitize_line(&name))
                                .await
                                .map(|_| ())
                                .map_err(|err| limit.told(failed("rename the room", &err))),
                            Err(err) => Err(err),
                        };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Name,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Name,
                        result: Err("Could not rename the room.".to_owned()),
                    },
                );
            }
            ManageCmd::SetOwnName { room_id, name } => {
                let refresh = self.refresh.clone();
                let own_room_names = self.own_room_names.clone();
                let people_poke = self.people_poke.clone();
                let own_refresh = self.own_refresh.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "your name in this room was changed");
                self.spawn_guarded_task(
                    "manage::set_own_name",
                    limit,
                    async move {
                        let result =
                            match super::people::set_room_display_name(&client, &room_id, name)
                                .await
                            {
                                Ok(applied) => {
                                    own_room_names.set(&room_id, applied);
                                    bump_refresh(&refresh, &room_id);
                                    own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                                    people_poke.notify_one();
                                    Ok(())
                                }
                                Err(err) => Err(limit.told(err)),
                            };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::OwnName,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::OwnName,
                        result: Err("Could not update your room display name.".to_owned()),
                    },
                );
            }
            ManageCmd::SetTopic { room_id, topic } => {
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEP, "the topic was changed");
                self.spawn_guarded_task(
                    "manage::set_topic",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => room
                                .set_room_topic(&sanitize(&topic))
                                .await
                                .map(|_| ())
                                .map_err(|err| limit.told(failed("change the topic", &err))),
                            Err(err) => Err(err),
                        };
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Topic,
                            result,
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Topic,
                        result: Err("Could not change the topic.".to_owned()),
                    },
                );
            }
            ManageCmd::SetFavourite { room_id, on } => {
                self.spawn_tag(
                    room_id,
                    "change the favourites",
                    Change::Favourite(on),
                    Limit::changes(STEPS, "the favourites were changed"),
                    move |room| async move { room.set_is_favourite(on, None).await },
                );
            }
            ManageCmd::SetLowPriority { room_id, on } => {
                self.spawn_tag(
                    room_id,
                    "change low priority",
                    Change::LowPriority(on),
                    Limit::changes(STEPS, "low priority was changed"),
                    move |room| async move { room.set_is_low_priority(on, None).await },
                );
            }
            ManageCmd::SetNotify { room_id, level } => {
                let settings = self.notify.clone();
                let relist = self.relist.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "the notifications of this room were changed");
                self.spawn_guarded_task(
                    "manage::set_notify",
                    limit,
                    async move {
                        let result = set_notify(&settings, &client, &room_id, level).await;
                        // The room list shows whether a room is muted. `settings` knows the
                        // change at once, but says nothing of it: only a change that comes
                        // with a sync is announced, and that can take a while.
                        if result.is_ok() {
                            relist.notify_one();
                        }
                        emit(ManageEvent::Done {
                            room_id,
                            change: Change::Notify,
                            result: result.map_err(|err| limit.told(err)),
                        });
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Notify,
                        result: Err("Could not update room notifications.".to_owned()),
                    },
                );
            }
            ManageCmd::SetJoinRule {
                room_id,
                rule,
                add,
                remove,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::JoinRule,
                    Limit::changes(STEPS, "who can join was changed"),
                    move |_, room| async move {
                        super::access::set_join_rule(&room, rule, &add, &remove).await
                    },
                );
            }
            ManageCmd::SetGuestAccess { room_id, access } => {
                self.spawn_setting(
                    room_id,
                    Change::GuestAccess(access),
                    Limit::changes(STEP, "guest access was changed"),
                    move |_, room| async move {
                        super::access::set_guest_access(&room, access).await
                    },
                );
            }
            ManageCmd::SetListed { room_id, listed } => {
                self.spawn_setting(
                    room_id,
                    Change::Listed(listed),
                    Limit::changes(STEP, "the public directory was changed"),
                    move |_, room| async move { super::access::set_listed(&room, listed).await },
                );
            }
            ManageCmd::Access { request, room_id } => {
                let room_fail = room_id.clone();
                self.spawn_guarded_task(
                    "manage::access",
                    Limit::asks(TASK_BUDGET),
                    super::access::answer(client, self.events.clone(), request, room_id),
                    ManageEvent::Access {
                        request,
                        room_id: room_fail,
                        listed: Err("Could not look this up in the public directory.".to_owned()),
                        guests: Err("Could not read guest access.".to_owned()),
                    },
                );
            }
            ManageCmd::SetHistoryVisibility {
                room_id,
                visibility,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::HistoryVisibility,
                    Limit::changes(STEP, "history visibility was changed"),
                    move |_, room| async move {
                        let target = visibility.to_ruma().ok_or_else(|| {
                            "That history visibility cannot be selected.".to_owned()
                        })?;
                        room.privacy_settings()
                            .update_room_history_visibility(target)
                            .await
                            .map_err(|err| failed("update history visibility", &err))
                    },
                );
            }
            ManageCmd::EnableEncryption { room_id } => {
                let door = self.door.clone();
                self.spawn_setting(
                    room_id,
                    Change::EnableEncryption,
                    Limit::changes(STEPS, "encryption was enabled"),
                    move |_, room| async move {
                        match door.encrypted_now(&room, on_server::ENCRYPTED).await {
                            Ok(true) => Err("Encryption is already enabled in this room.".into()),
                            Err(blocked @ Unsaid::Blocked(_)) => {
                                Err(blocked.told("enable encryption").into())
                            }
                            Err(_) => Err("Could not enable encryption: the server does not say \
                                           whether it is on already."
                                .into()),
                            Ok(false) => room
                                .enable_encryption()
                                .await
                                .map_err(|err| failed("enable encryption", &err)),
                        }
                    },
                );
            }
            ManageCmd::SetRoomAvatar {
                room_id,
                source,
                metadata,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::RoomAvatar,
                    Limit::changes(TASK_BUDGET, "the room picture was changed"),
                    move |client, room| async move {
                        let (mime, bytes) =
                            super::people::prepare_avatar_upload(&client, source, metadata).await?;
                        rt::timeout(
                            super::people::UPLOAD_TIMEOUT,
                            room.upload_avatar(&mime, bytes, None),
                        )
                        .await
                        .map_err(|_| requests::unsure("the room picture was changed"))?
                        .map(|_| ())
                        .map_err(|err| failed("update the room picture", &err))
                    },
                );
            }
            ManageCmd::RemoveRoomAvatar { room_id } => {
                self.spawn_setting(
                    room_id,
                    Change::RemoveRoomAvatar,
                    Limit::changes(STEP, "the room picture was removed"),
                    move |_, room| async move {
                        room.remove_avatar()
                            .await
                            .map(|_| ())
                            .map_err(|err| failed("remove the room picture", &err))
                    },
                );
            }
            ManageCmd::SetAddresses {
                room_id,
                canonical,
                alt_aliases,
            } => {
                self.spawn_setting(
                    room_id,
                    Change::Addresses,
                    Limit::changes(STEP, "the addresses were changed"),
                    move |_, room| async move {
                        let (main, alts) = parse_room_aliases(canonical, alt_aliases)?;
                        room.privacy_settings()
                            .update_canonical_alias(main, alts)
                            .await
                            .map_err(|err| failed("update the room addresses", &err))
                    },
                );
            }
            ManageCmd::CreateLocalAlias { room_id, alias } => {
                self.spawn_setting(
                    room_id,
                    Change::CreateLocalAlias,
                    Limit::changes(STEP, "the local address was created"),
                    move |client, room| async move {
                        let own = client
                            .user_id()
                            .ok_or_else(|| "Not signed in.".to_owned())?;
                        let alias_id = parse_local_alias(&alias, own.server_name())?;
                        client
                            .create_room_alias(&alias_id, room.room_id())
                            .await
                            .map_err(|err| failed("create that local address", &err.into()))
                    },
                );
            }
            ManageCmd::DeleteLocalAlias { room_id, alias } => {
                self.spawn_setting(
                    room_id,
                    Change::DeleteLocalAlias,
                    Limit::changes(STEP, "the local address was deleted"),
                    move |client, _| async move {
                        let own = client
                            .user_id()
                            .ok_or_else(|| "Not signed in.".to_owned())?;
                        let alias_id = parse_local_alias(&alias, own.server_name())?;
                        client
                            .remove_room_alias(&alias_id)
                            .await
                            .map_err(|err| failed("delete that local address", &err.into()))
                    },
                );
            }
            ManageCmd::SetDirect { room_id, direct } => {
                let (chats, door) = (self.direct_chats.clone(), self.door.clone());
                self.spawn_setting(
                    room_id,
                    Change::Direct(direct),
                    Limit::changes(
                        MEMBERS_TIMEOUT.saturating_add(STEPS),
                        "the direct-chat setting was changed",
                    ),
                    move |client, room| async move {
                        const WHAT: &str = "update the direct-chat setting";
                        let people = if direct {
                            // Nothing was sent yet: it could not be done.
                            let others = others_in(&client, &room, &door, WHAT).await?;
                            if others.is_empty() {
                                return Err(ALONE.into());
                            }
                            Some(others)
                        } else {
                            None
                        };
                        let marked = chats.mark(&room, people.as_deref()).await;
                        marked.map_err(|not| not.failed(WHAT))
                    },
                );
            }
            ManageCmd::SetPermissions { room_id, edit } => {
                let events = self.events.clone();
                let refresh = self.refresh.clone();
                let client = self.client.clone();
                let room_fail = room_id.clone();
                let limit = Limit::changes(STEPS, "the permissions were changed");
                let turns = self.level_turns.clone();
                self.spawn_guarded_task(
                    "manage::set_permissions",
                    limit,
                    async move {
                        let result = match room(&client, &room_id) {
                            Ok(room) => {
                                let set = super::levels::set_permissions(&room, &turns, &edit);
                                let res = set.await;
                                if res.is_ok() {
                                    emit_room_power(&events, &room).await;
                                    bump_refresh(&refresh, &room_id);
                                }
                                res.map_err(|err| limit.told(err))
                            }
                            Err(err) => Err(err),
                        };
                        let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                            room_id,
                            change: Change::Permissions,
                            result,
                        }));
                    },
                    ManageEvent::Done {
                        room_id: room_fail,
                        change: Change::Permissions,
                        result: Err("Could not update room permissions.".to_owned()),
                    },
                );
            }
            ManageCmd::CreateSpace {
                request,
                name,
                topic,
                alias,
            } => {
                self.spawn_guarded_task(
                    "manage::create_space",
                    super::spaces::CREATING,
                    super::spaces::answer_create(
                        self.client.clone(),
                        self.events.clone(),
                        request,
                        name,
                        topic,
                        alias,
                    ),
                    ManageEvent::SpaceCreated {
                        request,
                        result: Err("Could not create the space.".to_owned()),
                    },
                );
            }
            ManageCmd::EditSpace {
                request,
                space_id,
                child_id,
                edit,
            } => {
                let space_fail = space_id.clone();
                let child_fail = child_id.clone();
                self.spawn_guarded_task(
                    "manage::edit_space",
                    super::spaces::EDITING,
                    super::spaces::answer_edit(
                        self.client.clone(),
                        self.left.clone(),
                        self.events.clone(),
                        request,
                        space_id,
                        child_id,
                        edit,
                    ),
                    ManageEvent::SpaceEdited {
                        request,
                        space_id: space_fail,
                        child_id: child_fail,
                        edit,
                        result: Err("Could not update the space.".to_owned()),
                    },
                );
            }
        }
    }

    fn spawn_setting<F, Fut>(&mut self, room_id: String, change: Change, limit: Limit, work: F)
    where
        F: FnOnce(Client, Room) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = Result<(), Failed>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let room_fail = room_id.clone();
        self.spawn_guarded_task(
            "manage::setting",
            limit,
            async move {
                let result = match room(&client, &room_id) {
                    Ok(room) => work(client, room).await.map_err(|err| limit.told(err)),
                    Err(err) => Err(err),
                };
                if result.is_ok() {
                    bump_refresh(&refresh, &room_id);
                }
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                    room_id,
                    change,
                    result,
                }));
            },
            ManageEvent::Done {
                room_id: room_fail,
                change,
                result: Err("Could not save that room setting.".to_owned()),
            },
        );
    }

    fn spawn_tag<F, Fut>(
        &mut self,
        room_id: String,
        what: &'static str,
        change: Change,
        limit: Limit,
        work: F,
    ) where
        F: FnOnce(Room) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = matrix_sdk::Result<()>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let room_fail = room_id.clone();
        self.spawn_guarded_task(
            "manage::tag",
            limit,
            async move {
                let result = match room(&client, &room_id) {
                    Ok(room) => work(room)
                        .await
                        .map_err(|err| limit.told(failed(what, &err))),
                    Err(err) => Err(err),
                };
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Done {
                    room_id,
                    change,
                    result,
                }));
            },
            ManageEvent::Done {
                room_id: room_fail,
                change,
                result: Err("Could not update that room tag.".to_owned()),
            },
        );
    }

    /// `change`: whether this accepts what `user_id` asked for, to join.
    ///
    /// Without a budget around it: see [`super::invite::invite`], which bounds what can be.
    fn spawn_invitation(
        &mut self,
        request: u64,
        change: Change,
        room_id: String,
        user_id: String,
        share: bool,
        despite: Option<Doubt>,
    ) {
        let asked = if change == Change::AcceptKnock {
            Asked::Accept
        } else {
            Asked::Invite
        };
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let door = self.door.clone();
        let budget = self.task_budget;
        let fallback = ManageEvent::Invited {
            request,
            room_id: room_id.clone(),
            user_id: user_id.clone(),
            change,
            result: Err(InviteFailed::itself(format!("Could not {}.", asked.what()))),
        };
        self.spawn_guarded(
            "manage::invite",
            None,
            async move {
                let result = super::invite::invite(
                    &client,
                    &door,
                    &room_id,
                    &user_id,
                    asked,
                    share,
                    despite.as_ref(),
                    budget,
                )
                .await;
                if result.is_ok() {
                    bump_refresh(&refresh, &room_id);
                }
                let _ = events.send(MatrixEvent::Manage(ManageEvent::Invited {
                    request,
                    room_id,
                    user_id,
                    change,
                    result,
                }));
            },
            fallback,
        );
    }

    fn spawn_member_action<F, Fut>(
        &mut self,
        step: PersonStep,
        user_id: String,
        what: &'static str,
        limit: Limit,
        work: F,
    ) where
        F: FnOnce(Room, OwnedUserId) -> Fut + SendOutsideWasm + 'static,
        Fut: std::future::Future<Output = matrix_sdk::Result<()>> + SendOutsideWasm,
    {
        let client = self.client.clone();
        let events = self.events.clone();
        let refresh = self.refresh.clone();
        let failed = step
            .clone()
            .answer(Err("Could not complete that member action.".to_owned()));
        self.spawn_guarded_task(
            "manage::member_action",
            limit,
            async move {
                let room_id = &step.room_id;
                let result = with_member(&client, room_id, &user_id, what, async |room, user| {
                    work(room.clone(), user.to_owned()).await
                })
                .await;
                if result.is_ok() {
                    bump_refresh(&refresh, room_id);
                }
                let answer = step.answer(result.map_err(|err| limit.told(err)));
                let _ = events.send(MatrixEvent::Manage(answer));
            },
            failed,
        );
    }
}

/// A step on a person that is under way, as its answer names it.
#[derive(Clone)]
struct PersonStep {
    request: u64,
    room_id: String,
    change: Change,
}

impl PersonStep {
    fn new(request: u64, room_id: String, change: Change) -> Self {
        Self {
            request,
            room_id,
            change,
        }
    }

    fn answer(self, result: Result<(), String>) -> ManageEvent {
        ManageEvent::StepDone {
            request: self.request,
            room_id: self.room_id,
            change: self.change,
            result,
        }
    }
}

fn clean_reason(reason: Option<&str>) -> Option<String> {
    reason.map(sanitize).filter(|s| !crate::text::is_blank(s))
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) fn room(client: &Client, room_id: &str) -> Result<Room, String> {
    let id = RoomId::parse(room_id).map_err(|_| "That is not a room id.".to_owned())?;
    client
        .get_room(&id)
        .ok_or_else(|| "This room is not known yet.".to_owned())
}

/// Why something did not work, on its way to the user. Not words yet: where no answer came in
/// time, a change may have been made all the same, and whoever tells the user has to say which
/// of the two it was, a question or a change. (In a command of the [`Manager`]'s,
/// [`Limit::told`] does.)
#[must_use]
#[derive(PartialEq, Eq)]
pub(super) struct Failed {
    text: String,
    timed_out: bool,
}

impl Failed {
    /// "Could not `what`", of a change that was sent and that nobody answered in time.
    pub(super) fn unanswered(what: &'static str) -> Self {
        Self {
            text: requests::late(what),
            timed_out: true,
        }
    }

    /// "Could not …": nothing was changed, as with every question, or that is told with it.
    pub(super) fn could_not(self) -> String {
        self.text
    }

    /// Of a change: the server may have `done` it if it did not answer in time.
    pub(super) fn or_done(self, done: &'static str) -> String {
        if self.timed_out {
            requests::unsure(done)
        } else {
            self.text
        }
    }
}

/// Words that say all there is to say.
impl From<String> for Failed {
    fn from(text: String) -> Self {
        Self {
            text,
            timed_out: false,
        }
    }
}

impl From<&str> for Failed {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Hand-written: the text may hold the server's words.
impl fmt::Debug for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Failed")
            .field("timed_out", &self.timed_out)
            .finish_non_exhaustive()
    }
}

/// A `change` that is no command of the [`Manager`]'s, and gets `limit`. After that nobody
/// knows whether it is `done`.
pub(super) async fn changed<T>(
    limit: Duration,
    what: &'static str,
    done: &'static str,
    change: impl IntoFuture<Output = matrix_sdk::Result<T>>,
) -> Result<(), String> {
    match rt::timeout(limit, change.into_future()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(failed(what, &err).or_done(done)),
        Err(_) => Err(requests::unsure(done)),
    }
}

/// "Could not join: …", with the reason in words a person can act on.
pub(super) fn failed(what: &'static str, err: &matrix_sdk::Error) -> Failed {
    failed_saying(what, what, err)
}

/// [`failed`] for a `shown` text that names a server or a person: the log gets `what`
/// instead. The error's own text can name people, rooms and servers; its kind says
/// enough there.
pub(super) fn failed_saying(what: &'static str, shown: &str, err: &matrix_sdk::Error) -> Failed {
    let why = crate::logsafe::kind(err);
    tracing::warn!(%why, "could not {what}");
    let timed_out = why.timed_out();
    let why = if timed_out {
        requests::TOO_SLOW.to_owned()
    } else {
        explain(err)
    };
    Failed {
        text: format!("Could not {shown}: {why}"),
        timed_out,
    }
}

/// The server's own words, made safe and short.
fn server_text(err: &matrix_sdk::Error) -> Option<String> {
    let ErrorBody::Standard(body) = &err.as_client_api_error()?.body else {
        return None;
    };
    let text = sanitize_line(body.message.trim());
    (!text.is_empty()).then(|| truncate(&text, SERVER_TEXT))
}

pub(super) fn explain(err: &matrix_sdk::Error) -> String {
    explain_kind(
        err.client_api_error_kind(),
        server_text(err),
        matches!(err, matrix_sdk::Error::Http(http) if http.as_ruma_api_error().is_none()),
        || truncate(&sanitize_line(&err.to_string()), SERVER_TEXT),
    )
}

/// `said`: the server's words; `unreachable`: no answer came from a server at all;
/// `other`: the last resort for errors that are neither.
fn explain_kind(
    kind: Option<&ErrorKind>,
    said: Option<String>,
    unreachable: bool,
    other: impl FnOnce() -> String,
) -> String {
    let with = |ours: &str| match &said {
        Some(said) => format!("{ours} ({said})"),
        None => ours.to_owned(),
    };
    match kind {
        Some(ErrorKind::NotFound) => with("not found"),
        Some(
            ErrorKind::Forbidden
            | ErrorKind::UnableToAuthorizeJoin
            | ErrorKind::UnableToGrantJoin
            | ErrorKind::GuestAccessForbidden
            | ErrorKind::InviteBlocked,
        ) => with("not allowed"),
        Some(ErrorKind::LimitExceeded(_)) => {
            "the server asks to slow down; try again in a moment".to_owned()
        }
        Some(ErrorKind::RoomInUse) => "that address is already taken".to_owned(),
        Some(ErrorKind::BadAlias | ErrorKind::InvalidParam | ErrorKind::BadJson) => {
            with("the server did not accept it")
        }
        Some(_) => said.unwrap_or_else(|| "the server refused".to_owned()),
        None if unreachable => "the server could not be reached".to_owned(),
        None => other(),
    }
}

/// What a command that ran out of its time tells the user: its own failure, and why; of a
/// change, that the server may have `done` it.
fn too_slow(mut fallback: ManageEvent, done: Option<&'static str>) -> ManageEvent {
    let text = match &mut fallback {
        ManageEvent::Opened { result, .. }
        | ManageEvent::Knocked { result, .. }
        | ManageEvent::SpaceCreated { result, .. } => result.as_mut().err(),
        ManageEvent::Left { result, .. }
        | ManageEvent::Done { result, .. }
        | ManageEvent::StepDone { result, .. }
        | ManageEvent::SpaceEdited { result, .. } => result.as_mut().err(),
        ManageEvent::Info { result, .. } => result.as_mut().err(),
        ManageEvent::Preview { result, .. } => result.as_mut().err(),
        // Runs without a limit around it.
        ManageEvent::Invited { .. } => None,
        // Its requests have limits of their own, far shorter than this one.
        ManageEvent::Access { .. }
        | ManageEvent::PastMessages { .. }
        | ManageEvent::PersonChecked { .. } => None,
        ManageEvent::NoDirectChat { .. } | ManageEvent::Gone { .. } => None,
    };
    match (text, done) {
        (Some(text), Some(done)) => *text = requests::unsure(done),
        (Some(text), None) => {
            let stem = text.trim_end_matches('.').len();
            text.truncate(stem);
            text.push_str(": ");
            text.push_str(requests::TOO_SLOW);
        }
        (None, _) => {}
    }
    fallback
}

#[cfg(test)]
pub(super) mod tests;
