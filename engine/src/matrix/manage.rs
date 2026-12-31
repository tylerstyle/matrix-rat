//! Room management: joining, creating, leaving, inviting, and the details of a room
//! (members, roles, what we may do there).

mod actions;
mod commands;
mod details;
mod leaving;
mod watching;
#[cfg(all(test, not(target_family = "wasm")))]
mod while_fenced;

use super::answer::{
    self, Listener as _, Missed, afterwards, answer, answer_within, caught_within,
};
use super::crypto_handle::CryptoHandle;
use super::direct::{Door, Unsaid};
use super::directory::map_room_state;
use super::invite::{Asked, Doubt, InviteFailed, PastMessages};
use super::left::NoRoom;
use super::own_lists::DirectChats;
use super::requests::{self, STEP};
use super::{MatrixEvent, on_server};
use crate::rt::{self, JoinHandle};
use crate::text::{sanitize, sanitize_line, truncate};
use crate::way_out::WayOut;
use actions::{
    Chat, after_leaving, create, direct_chat, follow_tombstone, leave, parse_local_alias,
    parse_room_aliases, set_notify, upgrade, with_member,
};
pub(super) use actions::{join, notification_mode};
pub use commands::{Change, ManageCmd, ManageEvent};
pub use details::{
    MemberRole, NotifyLevel, PermissionsEdit, RoomDetails, RoomHistory, RoomImagePackInfo,
    RoomJoinRule, RoomKnockRequest, RoomMember, RoomPermissions, RoomRetention,
};
pub(super) use leaving::older_rooms;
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
use watching::{NoRetention, others_in, watch};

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

    /// What a command that ran out of its time tells the user: that it `failed`, and why; of a
    /// change, that the server may have made it.
    fn too_slow(self, failed: &str) -> String {
        match self.done {
            Some(done) => requests::unsure(done),
            None => format!("{}: {}", failed.trim_end_matches('.'), requests::TOO_SLOW),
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
    /// Whether the server has rules for how long messages are kept.
    no_retention: NoRetention,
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

/// Who may do what in `room` has changed. The open info is asked to look again at once, and not
/// only when what is returned here gets its turn: that reads the store for what the user may do
/// now, and tells the app. It may get stuck, or be given up.
pub(super) fn rights_changed(
    refresh: &Refresh,
    events: crate::matrix::MatrixEventTx,
    room: Room,
) -> impl Future<Output = ()> + use<> {
    bump_refresh(refresh, room.room_id().as_str());
    async move { emit_room_power(&events, &room).await }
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
            no_retention: NoRetention::default(),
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

    /// Does `work` in a task of its own, and tells what came of it. After a panic that is
    /// `failed`, and when the `limit` is over the same with the reason: the popup waiting for it
    /// would wait for ever on a request the browser never gives up.
    fn answer<T, E>(
        &mut self,
        label: &'static str,
        limit: Limit,
        event: impl FnOnce(Result<T, String>) -> ManageEvent + SendOutsideWasm + 'static,
        failed: &'static str,
        work: impl Future<Output = Result<T, E>> + SendOutsideWasm + 'static,
    ) where
        T: SendOutsideWasm + 'static,
        E: Into<Failed>,
    {
        // On the heap as soon as it is here: each function it is handed through would have it on the
        // worker's stack once more, or several times.
        let work = Box::pin(work);
        let work = async move { work.await.map(|done| (done, std::future::ready(()))) };
        self.answer_then(label, label, limit, event, failed, work);
    }

    /// [`Self::answer`] for `work` that leaves something to be put in order: what it returns
    /// beside its result. That is done before the answer goes out, but what the user asked for is
    /// done by then, and told so whatever becomes of the rest: it has the same time once more, and
    /// goes by the name `then` in the log.
    fn answer_then<T, E, Rest>(
        &mut self,
        label: &'static str,
        then: &'static str,
        limit: Limit,
        event: impl FnOnce(Result<T, String>) -> ManageEvent + SendOutsideWasm + 'static,
        failed: &'static str,
        work: impl Future<Output = Result<(T, Rest), E>> + SendOutsideWasm + 'static,
    ) where
        T: SendOutsideWasm + 'static,
        E: Into<Failed>,
        Rest: Future<Output = ()> + SendOutsideWasm + 'static,
    {
        // As in `answer`.
        let work = Box::pin(work);
        let time = limit.time.min(self.task_budget);
        let missed = move |missed| match missed {
            Missed::Panicked => Err(failed.to_owned()),
            Missed::Late => Err(limit.too_slow(failed)),
        };
        let work = async move { work.await.map_err(|err| limit.told(err.into())) };
        let work = caught_within(label, time, missed, work);
        let events = self.events.clone();
        self.start(async move {
            let result = match work.await {
                Ok((done, rest)) => {
                    afterwards(then, time, rest).await;
                    Ok(done)
                }
                Err(why) => Err(why),
            };
            events.tell(MatrixEvent::Manage(event(result)));
        });
    }

    /// [`Self::answer`] for a change to a room's settings. `work` gets the room's id.
    fn change<Fut>(
        &mut self,
        label: &'static str,
        room_id: String,
        change: Change,
        limit: Limit,
        failed: &'static str,
        work: impl FnOnce(Client, String) -> Fut,
    ) where
        Fut: Future<Output = Result<(), Failed>> + SendOutsideWasm + 'static,
    {
        let work = work(self.client.clone(), room_id.clone());
        let done = move |result| ManageEvent::Done {
            room_id,
            change,
            result,
        };
        self.answer(label, limit, done, failed, work);
    }

    /// For what the user only wants to know: `unknown` if nothing was found out. (The questions
    /// have limits of their own, far shorter than this one.)
    fn look<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> ManageEvent + SendOutsideWasm + 'static,
        unknown: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) {
        // As in `answer`.
        let work = Box::pin(work);
        self.start(answer_within(
            label,
            self.task_budget,
            self.events.clone(),
            |found| MatrixEvent::Manage(event(found)),
            |_| unknown,
            work,
        ));
    }

    /// Among [`Self::tasks`]: given up with the session.
    fn start(&mut self, task: impl Future<Output = ()> + SendOutsideWasm + 'static) {
        while self.tasks.try_join_next().is_some() {}
        self.tasks.spawn(task);
    }

    /// Every command runs in a task of its own: none of them may hold up the session.
    pub fn handle(&mut self, command: ManageCmd) {
        tracing::debug!(command = command.name(), "room management");
        let client = self.client.clone();
        match command {
            ManageCmd::Join {
                request,
                target,
                via,
            } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                self.answer(
                    "manage::join",
                    Limit::changes(TASK_BUDGET, "you joined the room"),
                    move |result| ManageEvent::Opened { request, result },
                    "Could not join the room.",
                    async move {
                        let room_id = join(&client, &left, &direct, &target, &via).await?;
                        // Joined (again): no longer a room that was left.
                        if let Ok(room_id) = <&RoomId>::try_from(room_id.as_str()) {
                            left.clear(room_id);
                        }
                        Ok::<_, Failed>(room_id)
                    },
                );
            }
            ManageCmd::FollowTombstone { request, room_id } => {
                let (left, direct) = (self.left.clone(), self.direct_chats.clone());
                self.answer(
                    "manage::follow_tombstone",
                    Limit::changes(TASK_BUDGET, "you joined the replacement room"),
                    move |result| ManageEvent::Opened { request, result },
                    "Could not open the replacement room.",
                    async move {
                        let room_id = follow_tombstone(&client, &left, &direct, &room_id).await?;
                        if let Ok(room_id) = <&RoomId>::try_from(room_id.as_str()) {
                            left.clear(room_id);
                        }
                        Ok::<_, Failed>(room_id)
                    },
                );
            }
            ManageCmd::Upgrade { request, room_id } => {
                let bridges = self.bridges.clone();
                self.answer(
                    "manage::upgrade",
                    Limit::changes(TASK_BUDGET, "the room was upgraded"),
                    move |result| ManageEvent::Opened { request, result },
                    "Could not upgrade the room.",
                    async move { upgrade(&client, &bridges, &room_id).await },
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
                let person = user_id.clone();
                self.answer_then(
                    "manage::direct_chat",
                    "manage::know_member",
                    limit,
                    move |chat| match chat {
                        Ok(None) => ManageEvent::NoDirectChat { request, user_id },
                        Ok(Some(room_id)) => ManageEvent::Opened {
                            request,
                            result: Ok(room_id),
                        },
                        Err(err) => ManageEvent::Opened {
                            request,
                            result: Err(err),
                        },
                    },
                    "Could not open the direct chat.",
                    async move {
                        let chat = direct_chat(&client, &left, &direct, &person, create).await?;
                        let (id, new) = match chat {
                            Some(Chat::New(room, person)) => {
                                (Some(room.room_id().to_string()), Some((room, person)))
                            }
                            Some(Chat::There(id)) => (Some(id), None),
                            None => (None, None),
                        };
                        let rest = async move {
                            if let Some((room, person)) = new {
                                super::verify::know_member(&room, &person, &door).await;
                            }
                        };
                        Ok::<_, Failed>((id, rest))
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
                self.answer(
                    "manage::create",
                    Limit::changes(TASK_BUDGET, "the room was created"),
                    move |result| ManageEvent::Opened { request, result },
                    "Could not create the room.",
                    async move { create(&client, name, topic, alias, encrypted).await },
                );
            }
            ManageCmd::Leave { room_id } => {
                let direct = self.direct_chats.clone();
                let leaving = leaving::Leaving {
                    crypto: self.crypto.clone(),
                    left: self.left.clone(),
                };
                let there = RoomId::parse(&room_id).ok();
                let there = there.and_then(|room_id| client.get_room(&room_id));
                let way = WayOut::from(map_room_state(there.map(|room| room.state())));
                let leaves = room_id.clone();
                self.answer_then(
                    "manage::leave",
                    "manage::after_leaving",
                    Limit::changes(TASK_BUDGET, way.unsure()),
                    move |result| ManageEvent::Left {
                        room_id,
                        way,
                        result,
                    },
                    way.broke_off(),
                    async move {
                        let left = leave(&client, &leaving, &leaves, way).await?;
                        let rest = async move {
                            after_leaving(&client, &direct, &leaving, left).await;
                        };
                        Ok::<_, Failed>(((), rest))
                    },
                );
            }
            ManageCmd::Preview {
                request,
                target,
                via,
            } => {
                let (left, door) = (self.left.clone(), self.door.clone());
                self.answer(
                    "manage::preview",
                    Limit::asks(TASK_BUDGET),
                    move |result| ManageEvent::Preview { request, result },
                    "Could not load the room preview.",
                    async move {
                        let preview =
                            super::directory::fetch_preview(&client, &left, &door, &target, via);
                        preview.await.map(Box::new)
                    },
                );
            }
            ManageCmd::Knock {
                request,
                target,
                via,
                reason,
            } => {
                self.answer(
                    "manage::knock",
                    Limit::changes(TASK_BUDGET, "the request to join went out"),
                    move |result| ManageEvent::Knocked { request, result },
                    "Could not ask to join the room.",
                    async move { super::directory::knock(&client, &target, via, reason).await },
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
                    self.events.tell(MatrixEvent::Manage(ManageEvent::Info {
                        room_id,
                        result: Err("You are not in this room any more.".to_owned()),
                    }));
                    return;
                }
                // Subscribe before spawning so changes arriving during the initial
                // store read still mark this watcher's receiver dirty.
                let refresh = self.refresh.watch(&room_id);
                let own_room_names = self.own_room_names.clone();
                let events = self.events.clone();
                let ended = ManageEvent::Info {
                    room_id: room_id.clone(),
                    result: Err("Room details stopped updating unexpectedly.".to_owned()),
                };
                let notify = self.notify.clone();
                let left = self.left.clone();
                let space_service = self.space_service.clone();
                let door = self.door.clone();
                let no_retention = self.no_retention.clone();
                self.watcher = Some(rt::spawn(answer::watch(
                    "manage::watch",
                    self.events.clone(),
                    MatrixEvent::Manage(ended),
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
                        no_retention,
                    ),
                )));
            }
            ManageCmd::StopInfo => self.stop_info(),
            ManageCmd::PastMessages { request, room_id } => {
                let door = self.door.clone();
                self.look(
                    "manage::past_messages",
                    move |past| ManageEvent::PastMessages { request, past },
                    PastMessages::Unknown,
                    async move {
                        match room(&client, &room_id) {
                            Ok(room) => super::invite::past_messages(&room, &door).await,
                            Err(_) => PastMessages::Unknown,
                        }
                    },
                );
            }
            ManageCmd::CheckPerson {
                request,
                room_id,
                user_id,
            } => {
                let door = self.door.clone();
                self.look(
                    "manage::check_person",
                    move |doubt| ManageEvent::PersonChecked { request, doubt },
                    Some(Doubt::Unchecked),
                    async move {
                        match room(&client, &room_id) {
                            Ok(room) => super::invite::doubt(&room, &door, &user_id).await,
                            Err(_) => Some(Doubt::Unchecked),
                        }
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
                let step = PersonStep::new(request, room_id.clone(), Change::SetRole);
                let turns = self.level_turns.clone();
                self.answer_then(
                    "manage::set_role",
                    "manage::rights_changed",
                    Limit::changes(STEPS, "the role was changed"),
                    |result| step.answer(result),
                    "Could not change that member's role.",
                    async move {
                        let level = Int::new(level)
                            .ok_or("Could not change role: power level out of range.")?;
                        let room = room(&client, &room_id)?;
                        let user = UserId::parse(&user_id).map_err(
                            |_| "Could not change that member's role: that is not a user ID.",
                        )?;
                        super::levels::set_role(&room, &turns, &user, level).await?;
                        Ok::<_, Failed>(((), rights_changed(&refresh, events_tx, room)))
                    },
                );
            }
            ManageCmd::SetName { room_id, name } => {
                self.change(
                    "manage::set_name",
                    room_id,
                    Change::Name,
                    Limit::changes(STEP, "the room was renamed"),
                    "Could not rename the room.",
                    |client, room_id| async move {
                        let room = room(&client, &room_id)?;
                        let renamed = room.set_name(sanitize_line(&name)).await;
                        renamed.map_err(|err| failed("rename the room", &err))?;
                        Ok(())
                    },
                );
            }
            ManageCmd::SetOwnName { room_id, name } => {
                let refresh = self.refresh.clone();
                let own_room_names = self.own_room_names.clone();
                let people_poke = self.people_poke.clone();
                let own_refresh = self.own_refresh.clone();
                self.change(
                    "manage::set_own_name",
                    room_id,
                    Change::OwnName,
                    Limit::changes(STEPS, "your name in this room was changed"),
                    "Could not update your room display name.",
                    |client, room_id| async move {
                        let setting = super::people::set_room_display_name(&client, &room_id, name);
                        own_room_names.set(&room_id, setting.await?);
                        bump_refresh(&refresh, &room_id);
                        own_refresh.send_modify(|n| *n = n.wrapping_add(1));
                        people_poke.notify_one();
                        Ok(())
                    },
                );
            }
            ManageCmd::SetTopic { room_id, topic } => {
                self.change(
                    "manage::set_topic",
                    room_id,
                    Change::Topic,
                    Limit::changes(STEP, "the topic was changed"),
                    "Could not change the topic.",
                    |client, room_id| async move {
                        let room = room(&client, &room_id)?;
                        let changed = room.set_room_topic(&sanitize(&topic)).await;
                        changed.map_err(|err| failed("change the topic", &err))?;
                        Ok(())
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
                self.change(
                    "manage::set_notify",
                    room_id,
                    Change::Notify,
                    Limit::changes(STEPS, "the notifications of this room were changed"),
                    "Could not update room notifications.",
                    |client, room_id| async move {
                        set_notify(&settings, &client, &room_id, level).await?;
                        // The room list shows whether a room is muted. `settings` knows the
                        // change at once, but says nothing of it: only a change that comes
                        // with a sync is announced, and that can take a while.
                        relist.notify_one();
                        Ok(())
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
                let of = room_id.clone();
                self.look(
                    "manage::access",
                    move |(listed, guests)| ManageEvent::Access {
                        request,
                        room_id,
                        listed,
                        guests,
                    },
                    (
                        Err("Could not look this up in the public directory.".to_owned()),
                        Err("Could not read guest access.".to_owned()),
                    ),
                    async move { super::access::look_up(&client, &of).await },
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
                            Ok(false) => {
                                let enabled = room.enable_encryption().await;
                                enabled.map_err(|err| failed("enable encryption", &err))?;
                                door.turned_encryption_on(&room).await;
                                Ok(())
                            }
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
                let turns = self.level_turns.clone();
                let of = room_id.clone();
                self.answer_then(
                    "manage::set_permissions",
                    "manage::rights_changed",
                    Limit::changes(STEPS, "the permissions were changed"),
                    move |result| ManageEvent::Done {
                        room_id: of,
                        change: Change::Permissions,
                        result,
                    },
                    "Could not update room permissions.",
                    async move {
                        let room = room(&client, &room_id)?;
                        super::levels::set_permissions(&room, &turns, &edit).await?;
                        Ok::<_, Failed>(((), rights_changed(&refresh, events, room)))
                    },
                );
            }
            ManageCmd::CreateSpace {
                request,
                name,
                topic,
                alias,
            } => {
                self.answer(
                    "manage::create_space",
                    Limit::changes(TASK_BUDGET, "the space was created"),
                    move |result| ManageEvent::SpaceCreated { request, result },
                    "Could not create the space.",
                    async move { super::spaces::create_space(&client, name, topic, alias).await },
                );
            }
            ManageCmd::EditSpace {
                request,
                space_id,
                child_id,
                edit,
            } => {
                let left = self.left.clone();
                let (space, child) = (space_id.clone(), child_id.clone());
                self.answer_then(
                    "manage::edit_space",
                    "manage::link_parent",
                    super::spaces::EDITING,
                    move |result| ManageEvent::SpaceEdited {
                        request,
                        space_id,
                        child_id,
                        edit,
                        result,
                    },
                    "Could not update the space.",
                    // The open info of the space is not asked to look again here: the store has
                    // the change only with the next sync, whose `m.space.child` event does that.
                    async move {
                        let edited =
                            super::spaces::edit_space(&client, &left, &space, &child, edit);
                        let link = edited.await?;
                        let rest = async move {
                            if let Some(link) = link {
                                super::spaces::link_parent(link).await;
                            }
                        };
                        Ok::<_, Failed>(((), rest))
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
        let refresh = self.refresh.clone();
        self.change(
            "manage::setting",
            room_id,
            change,
            limit,
            "Could not save that room setting.",
            |client, room_id| async move {
                let room = room(&client, &room_id)?;
                work(client, room).await?;
                bump_refresh(&refresh, &room_id);
                Ok(())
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
        self.change(
            "manage::tag",
            room_id,
            change,
            limit,
            "Could not update that room tag.",
            |client, room_id| async move {
                let changed = work(room(&client, &room_id)?).await;
                changed.map_err(|err| failed(what, &err))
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
        let refresh = self.refresh.clone();
        let door = self.door.clone();
        let budget = self.task_budget;
        let panicked = InviteFailed::itself(format!("Could not {}.", asked.what()));
        let (room, person) = (room_id.clone(), user_id.clone());
        self.start(answer(
            "manage::invite",
            self.events.clone(),
            move |result| {
                MatrixEvent::Manage(ManageEvent::Invited {
                    request,
                    room_id,
                    user_id,
                    change,
                    result,
                })
            },
            Err(panicked),
            async move {
                let result = super::invite::invite(
                    &client,
                    &door,
                    &room,
                    &person,
                    asked,
                    share,
                    despite.as_ref(),
                    budget,
                )
                .await;
                if result.is_ok() {
                    bump_refresh(&refresh, &room);
                }
                result
            },
        ));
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
        let refresh = self.refresh.clone();
        let room_id = step.room_id.clone();
        self.answer(
            "manage::member_action",
            limit,
            |result| step.answer(result),
            "Could not complete that member action.",
            async move {
                with_member(&client, &room_id, &user_id, what, async |room, user| {
                    work(room.clone(), user.to_owned()).await
                })
                .await?;
                bump_refresh(&refresh, &room_id);
                Ok::<_, Failed>(())
            },
        );
    }
}

/// A step on a person that is under way, as its answer names it.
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
    super::left::known_room(client, room_id).map_err(|no| {
        match no {
            NoRoom::NotAnId => "That is not a room id.",
            NoRoom::Unknown | NoRoom::NotIn => "This room is not known yet.",
        }
        .to_owned()
    })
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

#[cfg(test)]
pub(super) mod tests;
