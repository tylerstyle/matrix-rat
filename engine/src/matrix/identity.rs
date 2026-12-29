//! People whose encryption identity changed: the open room's list of them, and the
//! answers to it (accept a new identity, withdraw a verification).
//!
//! matrix-sdk keeps, for everyone it has met, the identity it saw first or the user accepted
//! ("pinned"), and whether they were ever verified. When the server hands out another, the
//! SDK tells each room that watches ([`Room::subscribe_to_identity_status_changes`]). Nothing
//! is held back meanwhile: matrix-sdk 0.21.0 shares room keys with all of a person's sessions
//! (`CollectStrategy::AllDevices`, its default).
//!
//! The worker owns every SDK object here. The UI sees plain data: for the room it asks
//! about, the people with a changed identity (the graver changes first, at most
//! [`LIST_MAX`] of them, all of them counted), and the outcome of what it asked for.
//! An answer is about the person: the SDK stores it once, and every room's watch hears
//! of it, so one acceptance counts in every room.
//!
//! A person counts as verified through the user's own identity. When that is replaced,
//! nobody is verified any more, and the SDK calls it a violation for each of them as if
//! theirs had changed. It is told apart here ([`Warning::Lapsed`]): their identity is still
//! the pinned one. For that, an identity that is verified gets pinned ([`keep_verified`]),
//! which the SDK leaves out.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::{pending, ready};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::encryption::identities::IdentityUpdates;
use matrix_sdk::ruma::{OwnedUserId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};
use matrix_sdk_base::crypto::types::MasterPubkey;
use matrix_sdk_base::crypto::{
    IdentityState, IdentityStatusChange, OtherUserIdentity, RoomIdentityProvider, UserIdentity,
};
use serde::Deserialize;
use tokio::sync::mpsc;

use super::MatrixEvent;
use super::direct::Door;
use crate::identity::{ChangedPerson, IdentityKey, LIST_MAX, Warning};
use crate::rt::{self, JoinHandle, JoinSet};

/// The most people with a warning kept for a room. The SDK keeps them all; a room where
/// more than this many changed is counted up to here, which says enough.
const WARNED_MAX: usize = 10_000;

/// At most this many people are remembered as looked at ([`Looked`]): some megabytes.
const LOOKED_MAX: usize = 50_000;

/// How long the server has to say what a person's identity is ([`ask_anew`]).
const ANEW_TIMEOUT: Duration = Duration::from_secs(15);

/// Shown when the store could not be written: the SDK's own words name the person.
const NOT_SAVED: &str = "Could not save that: the encryption store failed.";

/// Shown when a new identity was to be accepted, but the person had been verified
/// meanwhile and changed again: accepting would leave that standing.
const NOW_VERIFIED_CHANGED: &str =
    "Their verified identity changed: withdraw the verification, or verify them again.";

/// Shown when the identity that was to be decided about is not the one there is now.
const CHANGED_AGAIN: &str =
    "Their identity changed again meanwhile, so nothing was done. Ask them again, then decide.";

/// Shown when a verification was to be withdrawn while the user's own identity is another
/// one than this device had verified. It would forget for good that the person was verified,
/// and it may be the user's own identity that is to be put right.
pub const OWN_REPLACED: &str = "Your own encryption identity was replaced. Verify this device \
                                first (Settings → Encryption), then decide about others.";

// ----- what the UI sees ---------------------------------------------------------------

/// The room to watch, and the number the lists for it quote.
#[derive(Clone, PartialEq, Eq)]
pub struct Watch {
    pub id: u64,
    pub room_id: String,
}

pub enum IdentityCmd {
    /// Watch this room (the open one) instead of the one before, or none. While a room
    /// is watched, [`IdentityEvent::Changed`] is sent at once and on every change.
    Watch(Option<Watch>),
    /// Accept the person's new identity (for [`Warning::Changed`]), or withdraw their
    /// verification (for [`Warning::VerifiedChanged`] and [`Warning::Lapsed`]). `key`: the
    /// identity the user was told about; nothing is done if they have another one by now.
    Resolve {
        request: u64,
        user_id: String,
        warning: Warning,
        key: Option<IdentityKey>,
    },
}

/// Never prints the room or the person.
impl std::fmt::Debug for IdentityCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Watch(watch) => write!(f, "Watch({:?})", watch.as_ref().map(|watch| watch.id)),
            Self::Resolve {
                request, warning, ..
            } => write!(f, "Resolve(request {request}, {warning:?})"),
        }
    }
}

pub enum IdentityEvent {
    /// The people of the watched room whose identity changed, the graver changes first,
    /// at most [`LIST_MAX`]; `total` counts them all. Empty where the room is not
    /// watched after all (not joined, not encrypted, gone).
    Changed {
        watch: u64,
        people: Vec<ChangedPerson>,
        total: usize,
    },
    /// The outcome of a [`IdentityCmd::Resolve`]; the error is for the user.
    Resolved {
        request: u64,
        result: Result<(), String>,
    },
    /// The watcher stopped unexpectedly.
    WatchEnded { watch: u64, reason: String },
}

/// Never prints a person, nor the reason of a failure.
impl std::fmt::Debug for IdentityEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed {
                watch,
                people,
                total,
            } => write!(f, "Changed(watch {watch}, {} of {total})", people.len()),
            Self::Resolved { request, result } => {
                write!(f, "Resolved(request {request}, ok: {})", result.is_ok())
            }
            Self::WatchEnded { watch, .. } => write!(f, "WatchEnded(watch {watch})"),
        }
    }
}

// ----- the worker side ----------------------------------------------------------------

/// The people whose identity was looked at once in this session, for whether it is verified and
/// not pinned yet ([`keep_verified`]). What is new after that comes by the updates.
#[derive(Clone, Default)]
struct Looked(Arc<Mutex<LookedAt>>);

#[derive(Default)]
struct LookedAt {
    /// What the user's own identity was then: who counts as verified goes by it.
    own: serde_json::Value,
    people: HashSet<OwnedUserId>,
}

impl Looked {
    /// Takes out of `people` who was looked at while the user's own identity was `own`.
    fn leave_out(&self, own: serde_json::Value, people: &mut Vec<OwnedUserId>) {
        let mut looked = crate::locks::lock_or_recover(&self.0);
        if looked.own != own {
            // Everybody counts anew.
            looked.people.clear();
            looked.own = own;
        }
        people.retain(|user_id| !looked.people.contains(user_id));
    }

    /// The user's own identity is not known for sure now. Once it is again, everybody counts
    /// anew, also if it is the one from before: people may have changed meanwhile.
    fn forget(&self) {
        self.leave_out(serde_json::Value::Null, &mut Vec::new());
    }

    /// `user_id` was looked at. (Beyond the bound they are looked at again each time.)
    fn note(&self, user_id: OwnedUserId) {
        let mut looked = crate::locks::lock_or_recover(&self.0);
        if looked.people.len() < LOOKED_MAX {
            looked.people.insert(user_id);
        }
    }
}

/// Lives as long as a session.
pub struct Identities {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    looked: Looked,
    /// Runs [`keep`], from the first watch on.
    keeper: Option<JoinHandle<()>>,
    watcher: Option<JoinHandle<()>>,
    tasks: JoinSet<()>,
    /// The members of a watched room are loaded behind it.
    door: Door,
}

impl Identities {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        Self {
            client,
            events,
            looked: Looked::default(),
            keeper: None,
            watcher: None,
            tasks: JoinSet::new(),
            door: Door::default(),
        }
    }

    /// With the session's door (the default never closes).
    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    /// Every request runs in a task of its own: none may hold up the session.
    pub fn handle(&mut self, command: IdentityCmd) {
        while self.tasks.try_join_next().is_some() {}
        tracing::debug!(?command, "identities");
        match command {
            IdentityCmd::Watch(watch_for) => {
                if let Some(old) = self.watcher.take() {
                    old.abort();
                }
                if let Some(Watch { id, room_id }) = watch_for {
                    let client = self.client.clone();
                    let events = self.events.clone();
                    let looked = self.looked.clone();
                    if self.keeper.is_none() {
                        let (client, looked) = (client.clone(), looked.clone());
                        self.keeper =
                            Some(rt::spawn(crate::reply_guard::supervise_background_loop(
                                "identity::keep",
                                move || keep(client.clone(), looked.clone()),
                            )));
                    }
                    let (door, told) = (self.door.clone(), events.clone());
                    // The SDK loads who is in the room by itself, now and later on. (Begun anew,
                    // the watch tells first how it is then.)
                    let work = async move {
                        let watching = || {
                            let (client, looked) = (client.clone(), looked.clone());
                            watch(client, events.clone(), looked, id, room_id.clone())
                        };
                        door.anew_after_the_fence(watching).await;
                    };
                    self.watcher = Some(rt::spawn(run_guarded_identity_watch(id, told, work)));
                }
            }
            IdentityCmd::Resolve {
                request,
                user_id,
                warning,
                key,
            } => {
                let client = self.client.clone();
                let events = self.events.clone();
                self.tasks
                    .spawn(run_guarded_identity_resolve(request, events, async move {
                        resolve(&client, &user_id, warning, key).await
                    }));
            }
        }
    }

    /// How many members of `room` a watch would look at now.
    #[cfg(test)]
    pub(super) async fn still_to_look_at(&self, room: &Room) -> usize {
        to_look_at(room, &self.looked).await.len()
    }

    /// Whether the user's own identity is signed by `device` as this one knows it: with a new
    /// signature it counts as another one here ([`Looked`]).
    #[cfg(test)]
    pub(super) async fn own_is_signed_by(&self, room: &Room, device: &str) -> bool {
        let signature = format!("\"ed25519:{device}\"");
        let own = verified_own(room).await;
        own.is_some_and(|own| own.to_string().contains(&signature))
    }

    /// How many people are remembered as looked at.
    #[cfg(test)]
    pub(super) fn looked_at(&self) -> usize {
        crate::locks::lock_or_recover(&self.looked.0).people.len()
    }

    pub fn stop(&mut self) {
        if let Some(keeper) = self.keeper.take() {
            keeper.abort();
        }
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.tasks.abort_all();
    }
}

/// Panic-guarded wrapper for `Identity`'s room watcher.
async fn run_guarded_identity_watch(
    watch_id: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = ()>,
) {
    crate::reply_guard::run_or_reply_on_panic("identity::watch", work, move || {
        let _ = events.send(MatrixEvent::Identity(IdentityEvent::WatchEnded {
            watch: watch_id,
            reason: "Identity updates stopped unexpectedly.".to_owned(),
        }));
    })
    .await;
}

/// Panic-guarded wrapper for `IdentityCmd::Resolve`.
async fn run_guarded_identity_resolve(
    request: u64,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<(), String>>,
) {
    let events_fail = events.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "identity::resolve",
        async move {
            let result = work.await;
            let _ = events.send(MatrixEvent::Identity(IdentityEvent::Resolved {
                request,
                result,
            }));
        },
        move || {
            let _ = events_fail.send(MatrixEvent::Identity(IdentityEvent::Resolved {
                request,
                result: Err("Could not update the identity.".to_owned()),
            }));
        },
    )
    .await;
}

impl Drop for Identities {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The room, if it is one to watch: joined, and encrypted (or not known yet not to
/// be). In a room that is not encrypted, nobody's keys are used.
fn watchable(client: &Client, room_id: &str) -> Option<Room> {
    let room = client.get_room(&RoomId::parse(room_id).ok()?)?;
    let encryption = room.encryption_state();
    let plain = !encryption.is_encrypted() && !encryption.is_unknown();
    (room.state() == RoomState::Joined && !plain).then_some(room)
}

/// Keeps whoever is verified from now on, until it is aborted: also while no room is watched,
/// or one that is not encrypted is open. So the people who were looked at are forgotten here,
/// too, while the user's own identity is not known for sure. That goes by how it is now, not by
/// the update: when it is known again already, somebody may have been looked at since.
///
/// It also finds out who lost a change ([`Heard`]), and has them asked for by a task of its own,
/// which ends with this one: the updates do not wait for the server.
async fn keep(client: Client, looked: Looked) {
    let Ok(updates) = client.encryption().user_identities_stream().await else {
        return;
    };
    let own = client.user_id().map(ToOwned::to_owned);
    let mut updates = pin!(updates);
    let mut heard = Heard::default();
    let (anew, people) = mpsc::channel(WARNED_MAX);
    let mut asking = JoinSet::new();
    asking.spawn(ask_anew(client.clone(), people));
    while let Some(updates) = updates.next().await {
        if own.as_deref().is_some_and(|own| holds(&updates, own))
            && super::verify::own_identity_verified(&client).await == Some(false)
        {
            looked.forget();
        }
        for user_id in verified(&updates, own.as_deref()) {
            verified_here(&client, &user_id).await;
        }
        for (user_id, identity) in &updates.changed {
            if Some(user_id) != own.as_ref()
                && let Some(key) = key_of(identity.master_key())
                && heard.another(user_id, key)
                && kept(&client, user_id).await
            {
                // (Full: so many wait already that this one's turn would come too late.)
                let _ = anew.try_send(user_id.clone());
            }
        }
    }
}

/// The main key each person had in the last change of their identity.
///
/// The SDK pins an identity by writing all of it as it was read. Where the server's answer with
/// another one is stored in between, that one is lost, and the SDK asks for this person again
/// only when the server next mentions a change of theirs. Both writes are told, so it shows: the
/// key becomes another one, and the one in the store is the pinned one.
#[derive(Default)]
struct Heard(HashMap<OwnedUserId, IdentityKey>);

impl Heard {
    /// `user_id` has `key` now: whether that was another one the last time. (Beyond the bound
    /// nobody new is remembered.)
    fn another(&mut self, user_id: &UserId, key: IdentityKey) -> bool {
        if let Some(last) = self.0.get_mut(user_id) {
            return std::mem::replace(last, key) != key;
        }
        if self.0.len() < LOOKED_MAX {
            self.0.insert(user_id.to_owned(), key);
        }
        false
    }
}

/// Asks the server for the identity of each of `people`, one after the other: the SDK stores
/// what it answers, and says so where it is another one.
async fn ask_anew(client: Client, mut people: mpsc::Receiver<OwnedUserId>) {
    while let Some(user_id) = people.recv().await {
        let keys = client.encryption();
        match rt::timeout(ANEW_TIMEOUT, keys.request_user_identity(&user_id)).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                tracing::warn!(why = %crate::logsafe::kind(&err), "could not ask for an identity");
            }
            Err(_) => {
                tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not ask for an identity");
            }
        }
    }
}

/// How the people of a room stand, as the SDK says it whenever that changes.
///
/// Its stream reads the stores while it is asked for the next change, several things at the same
/// time, and a store has only a few connections. Asked in a `select!` beside other work, it
/// would keep them while that work is done, which may need one itself: then both would wait for
/// good, and the sync with them. So a task of its own asks, one time after the other and
/// whatever else is done meanwhile, until this is dropped.
struct Changes {
    news: mpsc::Receiver<Vec<IdentityStatusChange>>,
    _task: JoinSet<()>,
}

impl Changes {
    /// So many of them wait to be taken; the task asks for no more then.
    const WAITING_MAX: usize = 16;

    /// The people of `room` there is something to say of now (none, if nothing is), and the
    /// changes from then on, for the watch `id`: that is told to have ended, should the SDK
    /// panic.
    async fn of(
        room: &Room,
        id: u64,
        events: &crate::matrix::MatrixEventTx,
    ) -> matrix_sdk::Result<(Vec<IdentityStatusChange>, Self)> {
        #[expect(
            clippy::disallowed_methods,
            reason = "`Identities` gives up the watch at the fence"
        )]
        let changes = room.subscribe_to_identity_status_changes();
        let mut stream = Box::pin(changes.await?);
        // Its first item, those people, is ready before it waits for anything (the SDK works
        // it out when it is made). So the first list there is is the room as it is, not
        // "nobody" for a moment. Nothing is waited for between here and the task.
        let first = crate::wakers::next_now(stream.as_mut()).await;
        let (told, news) = mpsc::channel(Self::WAITING_MAX);
        let mut task = JoinSet::new();
        task.spawn(run_guarded_identity_watch(id, events.clone(), async move {
            while let Some(changes) = stream.next().await {
                if told.send(changes).await.is_err() {
                    return;
                }
            }
        }));
        Ok((
            first.flatten().unwrap_or_default(),
            Self { news, _task: task },
        ))
    }

    /// The next ones. `None`: there are no more.
    async fn next(&mut self) -> Option<Vec<IdentityStatusChange>> {
        self.news.recv().await
    }
}

/// Sends the people of the room whose identity changed, now and on every change, until
/// it is aborted. One task does all the sending, so an older list never arrives after
/// a newer one.
async fn watch(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    looked: Looked,
    id: u64,
    room_id: String,
) {
    let send = |people, total| {
        events
            .send(MatrixEvent::Identity(IdentityEvent::Changed {
                watch: id,
                people,
                total,
            }))
            .is_ok()
    };
    let Some(room) = watchable(&client, &room_id) else {
        send(Vec::new(), 0);
        return;
    };
    let (first, mut changes) = match Changes::of(&room, id, &events).await {
        Ok(changes) => changes,
        Err(err) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not watch identities");
            send(Vec::new(), 0);
            return;
        }
    };
    // The SDK says a person's state only when it becomes another one. Someone whose
    // verification lapsed with our own identity, and whose identity changes after that, stays
    // in the same state for it: so the identities themselves are watched, too.
    let mut identities = client
        .encryption()
        .user_identities_stream()
        .await
        .ok()
        .map(Box::pin);
    let own = client.user_id().map(ToOwned::to_owned);
    let mut warned = BTreeMap::new();
    take_in(&room, &mut warned, first).await;
    // Who is verified already is in no change the SDK says.
    let mut members = to_look_at(&room, &looked).await;
    loop {
        let (people, total) = listed(&room, &warned).await;
        if !send(people, total) {
            return;
        }
        // Until something is new for the list.
        loop {
            tokio::select! {
                // In this order: what is new comes before the look at the members, each of
                // whom can make something new.
                biased;
                news = changes.next() => {
                    let Some(news) = news else {
                        return;
                    };
                    take_in(&room, &mut warned, news).await;
                    break;
                }
                updates = async {
                    match identities.as_mut() {
                        Some(stream) => stream.next().await,
                        None => pending().await,
                    }
                } => {
                    let Some(updates) = updates else {
                        identities = None;
                        continue;
                    };
                    // With the user's own identity, who counts as verified changes for
                    // everybody, and no change says so of anybody: they are asked for anew,
                    // which begins with the room as it is now.
                    if own.as_deref().is_some_and(|own| holds(&updates, own))
                        && let Ok((first, anew)) = Changes::of(&room, id, &events).await
                    {
                        changes = anew;
                        warned.clear();
                        take_in(&room, &mut warned, first).await;
                        members = to_look_at(&room, &looked).await;
                        break;
                    }
                    // Also where the warning stays the same: it is about another identity.
                    let touched = touched(&warned, &updates, own.as_deref());
                    if !touched.is_empty() {
                        weigh(&room, &mut warned, touched).await;
                        break;
                    }
                }
                () = ready(()), if !members.is_empty() => {
                    if let Some(user_id) = members.pop() {
                        keep_verified_in(&room, &user_id).await;
                        looked.note(user_id);
                    }
                }
            }
        }
    }
}

/// The other members of the room who were not looked at yet, at most [`WARNED_MAX`]. Nobody
/// while the user's own identity is not verified: then nobody else is, either.
async fn to_look_at(room: &Room, looked: &Looked) -> Vec<OwnedUserId> {
    let client = room.client();
    let Some(own) = verified_own(room).await else {
        looked.forget();
        return Vec::new();
    };
    let who = RoomMemberships::JOIN | RoomMemberships::INVITE;
    let members = client.state_store().get_user_ids(room.room_id(), who).await;
    let mut members = members.unwrap_or_default();
    members.retain(|user_id| user_id != room.own_user_id());
    looked.leave_out(own, &mut members);
    members.truncate(WARNED_MAX);
    members
}

/// The user's own identity as it is now, with all its keys, to tell whether it is still the
/// same later. `None` while this device does not know it for sure.
async fn verified_own(room: &Room) -> Option<serde_json::Value> {
    match RoomIdentityProvider::user_identity(room, room.own_user_id()).await? {
        UserIdentity::Own(own) if own.is_verified() => serde_json::to_value(&*own).ok(),
        UserIdentity::Own(_) | UserIdentity::Other(_) => None,
    }
}

/// Whether `updates` hold something new about `user_id`.
fn holds(updates: &IdentityUpdates, user_id: &UserId) -> bool {
    updates.new.contains_key(user_id) || updates.changed.contains_key(user_id)
}

/// Whose warning may have become another one with `updates`: everybody's, if the user's own
/// identity (`own`) is among them.
fn touched(
    warned: &BTreeMap<OwnedUserId, Warning>,
    updates: &IdentityUpdates,
    own: Option<&UserId>,
) -> Vec<OwnedUserId> {
    let all = own.is_some_and(|own| holds(updates, own));
    warned
        .keys()
        .filter(|user_id| all || holds(updates, user_id))
        .cloned()
        .collect()
}

/// The other people in `updates` who are verified.
fn verified(updates: &IdentityUpdates, own: Option<&UserId>) -> Vec<OwnedUserId> {
    let of_both = updates.new.iter().chain(&updates.changed);
    of_both
        .filter(|(user_id, identity)| Some(&***user_id) != own && identity.is_verified())
        .map(|(user_id, _)| user_id.clone())
        .collect()
}

/// Takes `changes` in as the SDK says them, and looks closer at the people they are about.
async fn take_in(
    room: &Room,
    warned: &mut BTreeMap<OwnedUserId, Warning>,
    changes: Vec<IdentityStatusChange>,
) {
    let mut about = Vec::new();
    for change in &changes {
        if change.changed_to == IdentityState::Verified {
            keep_verified_in(room, &change.user_id).await;
        } else {
            about.push(change.user_id.clone());
        }
    }
    apply(warned, changes);
    weigh(room, warned, about).await;
}

/// Looks at the identities of those of `people` who have a warning, for which kind it is
/// ([`kind`]). Someone whose identity cannot be read keeps the warning there is.
async fn weigh(room: &Room, warned: &mut BTreeMap<OwnedUserId, Warning>, people: Vec<OwnedUserId>) {
    for user_id in people {
        if !warned.contains_key(&user_id) {
            continue;
        }
        let Some(UserIdentity::Other(identity)) =
            RoomIdentityProvider::user_identity(room, &user_id).await
        else {
            continue;
        };
        let now = kind(
            identity.has_verification_violation(),
            identity.identity_needs_user_approval(),
        );
        match now {
            Some(warning) => warned.insert(user_id, warning),
            None => warned.remove(&user_id),
        };
    }
}

/// What there is to say about a person: `violation`, they were verified and are not now;
/// `unapproved`, their identity is not the pinned one. Were they verified, and theirs is still
/// that one, it is most likely the user's own identity that changed. (Not for sure: somebody
/// who was verified while matrix-rat did not look, and that with another identity than the
/// first, has that first one pinned until they are seen once, see [`keep_verified`].)
fn kind(violation: bool, unapproved: bool) -> Option<Warning> {
    match (violation, unapproved) {
        (true, true) => Some(Warning::VerifiedChanged),
        (true, false) => Some(Warning::Lapsed),
        (false, true) => Some(Warning::Changed),
        (false, false) => None,
    }
}

/// Pins the identity of somebody who is verified, as if the user had accepted it: it is what
/// a change is measured by from then on ([`kind`]). The SDK keeps the one it saw first or that
/// was accepted last, also when another one is verified. Written only where it is not pinned
/// yet: everybody who watches identities hears of each write.
async fn keep_verified(identity: &OtherUserIdentity) {
    if !identity.is_verified() || pinned(identity) != Some(false) {
        return;
    }
    if let Err(err) = identity.pin_current_master_key().await {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not keep a verified identity");
    }
}

/// The same for `user_id`, as `room` knows them.
async fn keep_verified_in(room: &Room, user_id: &UserId) {
    if let Some(UserIdentity::Other(identity)) =
        RoomIdentityProvider::user_identity(room, user_id).await
    {
        keep_verified(&identity).await;
    }
}

/// Whether the identity `user_id` has now is the one a change is measured by.
pub(super) async fn kept(client: &Client, user_id: &UserId) -> bool {
    match seen(client, user_id).await {
        Some(identity) => pinned(&identity) == Some(true),
        None => false,
    }
}

/// Whether this identity is the pinned one. The SDK answers that only for somebody who is not
/// verified, but it is in what it writes to its store of anybody. `None` if it is not there.
fn pinned(identity: &OtherUserIdentity) -> Option<bool> {
    let stored = serde_json::to_value(&**identity).ok()?;
    let pinned = MasterPubkey::deserialize(stored.get("pinned_master_key")?).ok()?;
    Some(pinned.get_first_key() == identity.master_key().get_first_key())
}

/// Which identity has this main key.
pub(super) fn key_of(master: &MasterPubkey) -> Option<IdentityKey> {
    let key = master.get_first_key()?;
    Some(IdentityKey(*key.as_bytes()))
}

/// Takes in what the SDK says changed: a person with a warning is kept (with the
/// graver of the two kinds; [`weigh`] looks closer), one without is let go. A member who
/// left counts as without.
fn apply(warned: &mut BTreeMap<OwnedUserId, Warning>, changes: Vec<IdentityStatusChange>) {
    for change in changes {
        let warning = match change.changed_to {
            IdentityState::PinViolation => Warning::Changed,
            IdentityState::VerificationViolation => Warning::VerifiedChanged,
            IdentityState::Pinned | IdentityState::Verified => {
                warned.remove(&change.user_id);
                continue;
            }
        };
        if warned.len() < WARNED_MAX || warned.contains_key(&change.user_id) {
            warned.insert(change.user_id, warning);
        }
    }
}

/// Who goes into the list: the graver changes first, then by user ID (the order stays
/// put from one list to the next), at most [`LIST_MAX`].
fn order(warned: &BTreeMap<OwnedUserId, Warning>) -> Vec<(&OwnedUserId, Warning)> {
    let mut people: Vec<(&OwnedUserId, Warning)> = warned
        .iter()
        .map(|(user_id, warning)| (user_id, *warning))
        .collect();
    people.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    people.truncate(LIST_MAX);
    people
}

/// The list for the UI, with the names the room has for them and the identity each has now,
/// and how many there are.
async fn listed(
    room: &Room,
    warned: &BTreeMap<OwnedUserId, Warning>,
) -> (Vec<ChangedPerson>, usize) {
    let mut people = Vec::new();
    for (user_id, warning) in order(warned) {
        let member = room.get_member_no_sync(user_id).await.ok().flatten();
        let (name, ambiguous) = member.as_ref().map_or((None, false), |member| {
            (member.display_name(), member.name_ambiguous())
        });
        let key = match RoomIdentityProvider::user_identity(room, user_id).await {
            Some(UserIdentity::Other(identity)) => key_of(identity.master_key()),
            Some(UserIdentity::Own(_)) | None => None,
        };
        let person = ChangedPerson::new(user_id.to_string(), name, ambiguous, warning);
        people.push(person.with_key(key));
    }
    (people, warned.len())
}

/// Does what the user decided about the person. Only what was asked, and only where
/// it still fits ([`step`]): a verification is withdrawn only where the identity that
/// changed had been verified (and is not verified again), and a new identity is not
/// accepted over a verified one that changed. Asked again, or after another client
/// did it, it does nothing. Nor does it where their identity is not `key`, the one the user
/// was told about ([`CHANGED_AGAIN`]). While the user's own identity is another one than
/// this device had verified, no verification is withdrawn ([`OWN_REPLACED`]).
async fn resolve(
    client: &Client,
    user_id: &str,
    warning: Warning,
    key: Option<IdentityKey>,
) -> Result<(), String> {
    let user_id = UserId::parse(user_id).map_err(|_| "That is not a user ID.".to_owned())?;
    let identity = match client.encryption().get_user_identity(&user_id).await {
        Ok(Some(identity)) => identity,
        Ok(None) => return Err("This person has no encryption identity now.".to_owned()),
        Err(err) => {
            tracing::warn!(why = %crate::logsafe::kind(&err), "could not read an identity");
            return Err(NOT_SAVED.to_owned());
        }
    };
    // Where no room tells what is pinned, the graver kind: as their details say it.
    let unapproved = match seen(client, &user_id).await {
        Some(seen) => seen.identity_needs_user_approval(),
        None => true,
    };
    let now = kind(identity.has_verification_violation(), unapproved);
    let result = match step(warning, now) {
        Step::Pin | Step::Withdraw if key_of(identity.master_key()) != key => {
            return Err(CHANGED_AGAIN.to_owned());
        }
        // Pinning the identity there is now: the one the user was told about.
        Step::Pin => identity.pin().await,
        Step::Withdraw if super::verify::own_identity_replaced(client).await => {
            return Err(OWN_REPLACED.to_owned());
        }
        Step::Withdraw => identity.withdraw_verification().await,
        Step::Nothing => Ok(()),
        Step::Refuse => return Err(NOW_VERIFIED_CHANGED.to_owned()),
    };
    result.map_err(|err| {
        tracing::warn!(why = %crate::logsafe::kind(&err), "could not save an identity");
        NOT_SAVED.to_owned()
    })
}

/// What [`resolve`] does about a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Accept the new identity.
    Pin,
    /// Withdraw the verification (which accepts the new identity too).
    Withdraw,
    /// It is done already (another client did it, or they were verified again).
    Nothing,
    /// Not what they need now: nothing is done, and the warning stays.
    Refuse,
}

/// What to do for `warning`, which the user answered, where `now` is the one there is.
/// Accepting is refused where the person had been verified: the SDK's `pin` leaves the
/// verification violation standing, and the user would see the warning go while it is still
/// true. So is the withdrawal of a verification that was said to have lapsed, where the
/// person's identity changed by now: the user has not been told that.
fn step(warning: Warning, now: Option<Warning>) -> Step {
    use Warning as W;
    match (warning, now) {
        (W::Changed, None | Some(W::Changed)) => Step::Pin,
        (W::Changed, Some(W::VerifiedChanged | W::Lapsed)) => Step::Refuse,
        (W::Lapsed, Some(W::VerifiedChanged)) => Step::Refuse,
        (W::Lapsed, Some(W::Lapsed)) => Step::Withdraw,
        (W::VerifiedChanged, Some(W::VerifiedChanged | W::Lapsed)) => Step::Withdraw,
        (W::VerifiedChanged | W::Lapsed, None | Some(W::Changed)) => Step::Nothing,
    }
}

/// The person's identity as a room hands it out, for anyone, member or not: so any room will
/// do. It says whether the identity changed since it was pinned, which the SDK's own
/// `UserIdentity` does not. `None` without a room, or if it cannot be read.
pub(super) async fn seen(client: &Client, user_id: &UserId) -> Option<OtherUserIdentity> {
    let room = client.rooms().into_iter().next()?;
    match RoomIdentityProvider::user_identity(&room, user_id).await? {
        UserIdentity::Other(identity) => Some(identity),
        UserIdentity::Own(_) => None,
    }
}

/// Whether the person's identity changed since it was first seen, and was not
/// accepted or verified since: the mark in their details. `None` if no room says.
/// Somebody who is verified has theirs pinned on the way ([`keep_verified`]).
pub(super) async fn changed_unaccepted(client: &Client, user_id: &UserId) -> Option<bool> {
    let identity = seen(client, user_id).await?;
    keep_verified(&identity).await;
    Some(identity.identity_needs_user_approval())
}

/// The person was verified just now, here: that is the identity a change is measured by.
pub(super) async fn verified_here(client: &Client, user_id: &UserId) {
    if let Some(identity) = seen(client, user_id).await {
        keep_verified(&identity).await;
    }
}

#[cfg(test)]
pub(in crate::matrix) mod tests {
    use matrix_sdk::ruma::user_id;

    use super::*;

    fn change(user_id: &UserId, to: IdentityState) -> IdentityStatusChange {
        IdentityStatusChange {
            user_id: user_id.to_owned(),
            changed_to: to,
        }
    }

    #[test]
    fn another_key_than_the_last_one_is_noticed_for_each_person() {
        let bob = user_id!("@bob:example.org");
        let carol = user_id!("@carol:example.org");
        let (first, second) = (IdentityKey([1; 32]), IdentityKey([2; 32]));
        let mut heard = Heard::default();
        assert!(!heard.another(bob, first), "nothing was heard before");
        assert!(!heard.another(bob, first));
        assert!(heard.another(bob, second));
        assert!(!heard.another(carol, first), "of nobody else");
        assert!(heard.another(bob, first), "and back");
        assert!(!heard.another(bob, first));
    }

    #[test]
    fn a_violation_is_kept_and_a_pin_a_verification_or_leaving_lets_it_go() {
        let bob = user_id!("@bob:example.org");
        let carol = user_id!("@carol:example.org");
        let dave = user_id!("@dave:example.org");
        let mut warned = BTreeMap::new();
        apply(
            &mut warned,
            vec![
                change(bob, IdentityState::PinViolation),
                change(carol, IdentityState::VerificationViolation),
                change(dave, IdentityState::Verified),
            ],
        );
        assert_eq!(warned.get(bob), Some(&Warning::Changed));
        assert_eq!(warned.get(carol), Some(&Warning::VerifiedChanged));
        assert_eq!(warned.get(dave), None);
        // Accepted (or left the room: the SDK says "pinned" then too), and verified.
        apply(
            &mut warned,
            vec![
                change(bob, IdentityState::Pinned),
                change(carol, IdentityState::Verified),
            ],
        );
        assert!(warned.is_empty());
    }

    #[test]
    fn an_acceptance_is_refused_for_someone_whose_verified_identity_changed() {
        let changed = Some(Warning::Changed);
        let verified_changed = Some(Warning::VerifiedChanged);
        let lapsed = Some(Warning::Lapsed);
        assert_eq!(step(Warning::Changed, changed), Step::Pin);
        // They were verified meanwhile and changed again: pinning would leave the
        // violation, and the warning would go while it still stands.
        assert_eq!(step(Warning::Changed, verified_changed), Step::Refuse);
        assert_eq!(step(Warning::Changed, lapsed), Step::Refuse);
        assert_eq!(step(Warning::Lapsed, lapsed), Step::Withdraw);
        // Theirs changed after the user was told that only the verification lapsed.
        assert_eq!(step(Warning::Lapsed, verified_changed), Step::Refuse);
        assert_eq!(
            step(Warning::VerifiedChanged, verified_changed),
            Step::Withdraw
        );
        assert_eq!(step(Warning::VerifiedChanged, lapsed), Step::Withdraw);
        // Withdrawn, or verified again, elsewhere: nothing left to do.
        for now in [None, changed] {
            assert_eq!(step(Warning::VerifiedChanged, now), Step::Nothing);
            assert_eq!(step(Warning::Lapsed, now), Step::Nothing);
        }
    }

    #[test]
    fn the_list_puts_verified_changes_first_then_goes_by_id_and_stops_at_the_most() {
        let mut warned = BTreeMap::new();
        for n in 0..LIST_MAX + 5 {
            warned.insert(
                OwnedUserId::try_from(format!("@p{n:03}:example.org")).unwrap(),
                Warning::Changed,
            );
        }
        warned.insert(
            OwnedUserId::try_from("@zed:example.org").unwrap(),
            Warning::VerifiedChanged,
        );
        let listed: Vec<(&str, Warning)> = order(&warned)
            .into_iter()
            .map(|(user_id, warning)| (user_id.as_str(), warning))
            .collect();
        assert_eq!(listed.len(), LIST_MAX);
        assert_eq!(listed[0], ("@zed:example.org", Warning::VerifiedChanged));
        assert_eq!(listed[1], ("@p000:example.org", Warning::Changed));
        assert_eq!(listed[2], ("@p001:example.org", Warning::Changed));
    }

    #[test]
    fn a_room_with_ever_more_changes_keeps_at_most_so_many() {
        let mut warned = BTreeMap::new();
        let changes = (0..WARNED_MAX + 10)
            .map(|n| IdentityStatusChange {
                user_id: OwnedUserId::try_from(format!("@p{n}:example.org")).unwrap(),
                changed_to: IdentityState::PinViolation,
            })
            .collect();
        apply(&mut warned, changes);
        assert_eq!(warned.len(), WARNED_MAX);
        // One already kept can still turn graver.
        let first = OwnedUserId::try_from("@p0:example.org").unwrap();
        apply(
            &mut warned,
            vec![IdentityStatusChange {
                user_id: first.clone(),
                changed_to: IdentityState::VerificationViolation,
            }],
        );
        assert_eq!(warned.get(&first), Some(&Warning::VerifiedChanged));
    }

    #[test]
    fn commands_and_events_name_no_room_no_person_and_no_error() {
        let commands = [
            IdentityCmd::Watch(Some(Watch {
                id: 3,
                room_id: "!secret:example.org".into(),
            })),
            IdentityCmd::Watch(None),
            IdentityCmd::Resolve {
                request: 4,
                user_id: "@bob:example.org".into(),
                warning: Warning::VerifiedChanged,
                key: Some(IdentityKey([213; 32])),
            },
        ];
        let events = [
            IdentityEvent::Changed {
                watch: 3,
                people: vec![
                    ChangedPerson::new(
                        "@bob:example.org".into(),
                        Some("Bob Secret"),
                        true,
                        Warning::Changed,
                    )
                    .with_key(Some(IdentityKey([213; 32]))),
                ],
                total: 7,
            },
            IdentityEvent::Resolved {
                request: 4,
                result: Err("raw error detail".into()),
            },
        ];
        let text = format!("{commands:?} {events:?}");
        for private in ["secret", "Secret", "bob", "example", "raw error", "213"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
        assert!(text.contains("Watch(Some(3))"), "{text}");
        assert!(text.contains("Changed(watch 3, 1 of 7)"), "{text}");
        assert!(text.contains("Resolved(request 4, ok: false)"), "{text}");
    }

    // ----- against a homeserver -------------------------------------------------------
    //
    // Start one with `scripts/dev-homeserver.sh`; then
    // `cargo test identity::tests -- --ignored --nocapture --test-threads=1`. The test
    // makes its own accounts (see `verify::tests::new_account`).

    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::encryption::CrossSigningResetAuthType;
    use matrix_sdk::ruma::OwnedRoomId;
    use matrix_sdk::ruma::api::client::uiaa::{MatrixUserIdentifier, UserIdentifier};

    use crate::matrix::verify::tests::{homeserver, new_account, trace, wait_for, worker_paths};
    use crate::matrix::{MatrixCmd, MatrixHandle, RoomCategory, UserVerifyStatus, spawn};

    /// A plain SDK client (like Element would be) logged in, synced once.
    async fn plain_login(name: &str, password: &str) -> Client {
        let client = Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await
            .expect("client");
        client
            .matrix_auth()
            .login_username(name, password)
            .send()
            .await
            .expect("login");
        client
            .sync_once(SyncSettings::default())
            .await
            .expect("first sync");
        client
    }

    /// Gives the account a new identity (new cross-signing keys), over the one it has
    /// if it has one, as "reset your identity" in another client does.
    pub(in crate::matrix) async fn new_identity(client: &Client, password: &str) {
        let user_id = client.user_id().expect("logged in").to_string();
        let Some(handle) = client
            .encryption()
            .reset_cross_signing()
            .await
            .expect("reset asked for")
        else {
            // Servers that follow MSC3967 take the first identity without a password.
            return;
        };
        let CrossSigningResetAuthType::Uiaa(uiaa) = handle.auth_type() else {
            panic!("the test server takes the password");
        };
        let auth = uiaa.as_password_auth_data(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id)),
            password.to_owned(),
        );
        handle.auth(auth).await.expect("new identity uploaded");
    }

    /// An encrypted room of `owner`'s, `guest` invited.
    async fn encrypted_room(owner: &Client, guest: &UserId) -> OwnedRoomId {
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::InitialStateEvent;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        let mut create = CreateRoom::new();
        create.invite = vec![guest.to_owned()];
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        owner
            .create_room(create)
            .await
            .expect("room")
            .room_id()
            .to_owned()
    }

    /// The next list for watch `id`, once `check` accepts it.
    async fn list_for(
        events: &mut crate::matrix::MatrixEventRx,
        id: u64,
        what: &str,
        mut check: impl FnMut(&[ChangedPerson]) -> bool,
    ) -> Vec<ChangedPerson> {
        let mut got = None;
        wait_for(events, what, |event| {
            if let MatrixEvent::Identity(IdentityEvent::Changed { watch, people, .. }) = event
                && *watch == id
                && check(people)
            {
                got = Some(people.clone());
            }
            got.is_some()
        })
        .await;
        got.unwrap_or_default()
    }

    /// What the person's details say about their identity.
    async fn status(
        alice: &MatrixHandle,
        events: &mut crate::matrix::MatrixEventRx,
        request: u64,
        user_id: &UserId,
    ) -> UserVerifyStatus {
        alice.send(MatrixCmd::FetchUserProfile {
            request,
            user_id: user_id.to_string(),
            room_id: None,
        });
        let mut got = None;
        wait_for(events, "the person's details", |event| {
            if let MatrixEvent::UserProfile {
                request: answered,
                result,
            } = event
                && *answered == request
            {
                got = Some(result.as_ref().expect("details").verify);
            }
            got.is_some()
        })
        .await;
        got.unwrap_or_default()
    }

    /// Bob resets his identity: Alice's rooms with him say so, and so do his details.
    /// Accepting it once (from either room) clears it in both, the one watched at that
    /// moment at once.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_reset_identity_warns_in_every_shared_room_and_one_acceptance_clears_them_all() {
        trace();
        let (alice_name, alice_password) = new_account("ratidal").await;
        let (bob_name, bob_password) = new_account("ratidbob").await;
        let bob = plain_login(&bob_name, &bob_password).await;
        new_identity(&bob, &bob_password).await;
        let bob_id = bob.user_id().expect("logged in").to_owned();
        let alice_id =
            UserId::parse(format!("@{alice_name}:{}", bob_id.server_name())).expect("user id");
        let rooms = [
            encrypted_room(&bob, &alice_id).await,
            encrypted_room(&bob, &alice_id).await,
        ];
        let root = std::env::temp_dir().join(format!("matrix-rat-{alice_name}"));
        let (alice, mut events) = spawn(worker_paths(&root, "a"));
        alice.send(MatrixCmd::LoginPassword {
            homeserver: homeserver(),
            username: alice_name.clone(),
            password: alice_password.clone().into(),
        });
        let listed_as = |list: &[crate::matrix::RoomSummary], category: RoomCategory| {
            rooms.iter().all(|id| {
                list.iter()
                    .any(|room| room.id == id.as_str() && room.category == category)
            })
        };
        wait_for(&mut events, "both invitations", |event| {
            matches!(event, MatrixEvent::Rooms(list)
                if listed_as(list.as_slice(), RoomCategory::Invite))
        })
        .await;
        for id in &rooms {
            alice.send(MatrixCmd::Join {
                room_id: id.to_string(),
            });
        }
        wait_for(&mut events, "both rooms joined", |event| {
            matches!(event, MatrixEvent::Rooms(list)
                if listed_as(list.as_slice(), RoomCategory::Room))
        })
        .await;
        // The first identity Alice sees of Bob is taken as his.
        assert_eq!(
            status(&alice, &mut events, 1, &bob_id).await,
            UserVerifyStatus::Unverified
        );
        let watch_room = |id: u64, room: &OwnedRoomId| {
            alice.send(MatrixCmd::Identity(IdentityCmd::Watch(Some(Watch {
                id,
                room_id: room.to_string(),
            }))));
        };
        watch_room(1, &rooms[0]);
        list_for(&mut events, 1, "nobody in room 1 yet", <[_]>::is_empty).await;

        new_identity(&bob, &bob_password).await;
        let only_bob = |people: &[ChangedPerson]| {
            matches!(people, [person] if person.user_id == bob_id.as_str()
                && person.warning == Warning::Changed)
        };
        // Alice's sync brings the news: room 1, watched, shows him at once.
        list_for(&mut events, 1, "Bob in room 1", only_bob).await;
        assert_eq!(
            status(&alice, &mut events, 2, &bob_id).await,
            UserVerifyStatus::Changed
        );
        // Room 2 shows him too.
        watch_room(2, &rooms[1]);
        let told = list_for(&mut events, 2, "Bob in room 2", only_bob).await;

        // Accepted once: room 2, watched, lets him go at once.
        alice.send(MatrixCmd::Identity(IdentityCmd::Resolve {
            request: 3,
            user_id: bob_id.to_string(),
            warning: Warning::Changed,
            key: told[0].key,
        }));
        wait_for(&mut events, "the acceptance", |event| {
            matches!(
                event,
                MatrixEvent::Identity(IdentityEvent::Resolved {
                    request: 3,
                    result: Ok(())
                })
            )
        })
        .await;
        list_for(&mut events, 2, "nobody in room 2", <[_]>::is_empty).await;
        // And room 1 has nobody either: the acceptance is about Bob, not a room.
        watch_room(3, &rooms[0]);
        let room_1 = list_for(&mut events, 3, "room 1 again", |_| true).await;
        assert!(room_1.is_empty(), "{room_1:?}");
        assert_eq!(
            status(&alice, &mut events, 4, &bob_id).await,
            UserVerifyStatus::Unverified
        );

        alice.send(MatrixCmd::Logout);
        wait_for(&mut events, "the logout", |event| {
            matches!(event, MatrixEvent::LoggedOut)
        })
        .await;
        alice.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while events.recv().await.is_some() {}
        })
        .await;
        let _ = bob.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Panics inside identity watch and resolve tasks emit `WatchEnded` /
    /// `Resolved(Err)` fallbacks instead of wedging the identity modal.
    #[tokio::test]
    async fn panicking_identity_watch_and_resolve_emit_fallbacks() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_identity_watch(4, tx.clone(), async {
            panic!("synthetic identity watch panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::Identity(IdentityEvent::WatchEnded {
                watch: 4,
                ..
            }))
        ));

        super::run_guarded_identity_resolve(8, tx, async {
            panic!("synthetic identity resolve panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::Identity(IdentityEvent::Resolved {
                request: 8,
                result: Err(_),
            }))
        ));
    }
}
