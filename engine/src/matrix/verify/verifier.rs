//! The [`Verifier`] of a session: what it listens to in the sync, the tasks it keeps running, the
//! commands of the app, and how it all ends with the session.

use std::future::{Future, pending};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use matrix_sdk::event_handler::RawEvent;
use matrix_sdk::ruma::MilliSecondsSinceUnixEpoch;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::room::encrypted::OriginalSyncRoomEncryptedEvent;
use matrix_sdk::ruma::events::room::message::OriginalSyncRoomMessageEvent;
use matrix_sdk::ruma::events::secret::send::ToDeviceSecretSendEvent;
use matrix_sdk::ruma::events::{AnyMessageLikeEvent, AnySyncMessageLikeEvent, MessageLikeEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::{Client, Room, SendOutsideWasm};
use tokio::sync::Notify;
use tokio::sync::mpsc::unbounded_channel;

use super::elsewhere::Elsewhere;
use super::flow::Target;
use super::hurry::{HURRY, KeyRequestWakes, UTD_FRESH_MS, megolm_session, send_queued};
use super::incoming::{Looks, addressed_to, in_room_step, is_fresh, within};
use super::own_identity::{own_identity_there, refresh_own_keys, set_up};
#[cfg(test)]
use super::signing_keys::KEY_WAIT;
use super::status::{AskAgain, watch_security};
use super::{Answer, Incoming, Verifier, VerifyCmd, late};
use crate::matrix::crypto_handle::CryptoHandle;
use crate::matrix::direct::Door;
use crate::matrix::own_lists::DirectChats;
use crate::matrix::sync_back::SyncBack;
use crate::matrix::{MatrixEvent, own_keys};
use crate::rt::{self, JoinSet};
use crate::time::Instant;

impl Verifier {
    /// `door` is the session's.
    pub(in crate::matrix) fn start(
        client: &Client,
        crypto: &CryptoHandle,
        events: crate::matrix::MatrixEventTx,
        door: Door,
    ) -> Self {
        let (tx, incoming) = unbounded_channel();
        let to_device = tx.clone();
        let from_device =
            client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
                let tx = to_device.clone();
                async move {
                    let _ = tx.send(Incoming {
                        sender: ev.sender,
                        flow_id: ev.content.transaction_id.to_string(),
                        fresh: is_fresh(ev.content.timestamp),
                        event: None,
                        again: false,
                    });
                }
            });
        // Requests from other people arrive as messages in a direct chat.
        let own = client.user_id().map(ToOwned::to_owned);
        let requests = tx.clone();
        let in_room =
            client.add_event_handler(move |ev: OriginalSyncRoomMessageEvent, room: Room| {
                let addressed = addressed_to(&ev.content.msgtype, own.as_deref());
                let event = addressed.then(|| {
                    let event = ev.into_full_event(room.room_id().to_owned());
                    AnyMessageLikeEvent::RoomMessage(MessageLikeEvent::Original(event))
                });
                if let Some(request) = event.and_then(|e| Incoming::in_chat(&e, own.as_deref())) {
                    let _ = requests.send(request);
                }
                async {}
            });
        // Steps of a verification in a room: the SDK has worked them in by the time
        // handlers run, and queued its answer, which `send_queued` gets on its way.
        let wake = Arc::new(Notify::new());
        let own = client.user_id().map(ToOwned::to_owned);
        let poke = wake.clone();
        let elsewhere = Arc::new(Elsewhere::default());
        let answered = elsewhere.clone();
        let steps = client.add_event_handler(move |ev: AnySyncMessageLikeEvent| {
            let poke = poke.clone();
            answered.note(&ev, own.as_deref());
            let step = in_room_step(&ev, own.as_deref());
            async move {
                if step {
                    poke.notify_one();
                }
            }
        });
        // A message that is still encrypted when handlers run could not be decrypted
        // (handlers get the decrypted event otherwise), and the SDK has queued its
        // request for the key. Only events from sync come here, never loaded history.
        let key_wakes = Arc::new(Mutex::new(KeyRequestWakes::new(Instant::now())));
        // Whether a key request can be waiting at all; kept by the status watcher.
        let askable = Arc::new(AtomicBool::new(false));
        let can_ask = askable.clone();
        let ration = key_wakes.clone();
        let poke = wake.clone();
        // It may be a step of a verification: those are read once the key comes.
        let unread = Arc::new(late::Unreadable::default());
        let noted = unread.clone();
        let undecrypted = client.add_event_handler(
            move |ev: OriginalSyncRoomEncryptedEvent, room: Room, raw: RawEvent| {
                let fresh = within(
                    MilliSecondsSinceUnixEpoch::now(),
                    ev.origin_server_ts,
                    UTD_FRESH_MS,
                );
                let hurry = megolm_session(&ev.content).is_some_and(|session| {
                    let raw = Raw::from_json(raw.0);
                    noted.add(room.room_id(), session, raw, ev.origin_server_ts);
                    ration.lock().is_ok_and(|mut ration| {
                        ration.allow(
                            Instant::now(),
                            session,
                            fresh,
                            can_ask.load(Ordering::Relaxed),
                        )
                    })
                });
                if hurry {
                    poke.notify_one();
                }
                async {}
            },
        );
        let refresh = Arc::new(Notify::new());
        // After a verification, the other device sends the keys this one lacks. The SDK
        // has stored them by the time handlers run.
        let poke = refresh.clone();
        let secrets = client.add_event_handler(move |_: ToDeviceSecretSendEvent| {
            let poke = poke.clone();
            async move { poke.notify_one() }
        });
        let own_keys = own_keys::Found::new(refresh.clone(), wake.clone());
        let sync_back = SyncBack::default();
        let mut tasks = JoinSet::new();
        {
            let (client, door) = (client.clone(), door.clone());
            let events = events.clone();
            let refresh = refresh.clone();
            let askable = askable.clone();
            let own_keys = own_keys.clone();
            let sync_back = sync_back.clone();
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop(
                    "verify::watch_security",
                    move || {
                        watch_security(
                            client.clone(),
                            door.clone(),
                            events.clone(),
                            refresh.clone(),
                            askable.clone(),
                            own_keys.clone(),
                            AskAgain::new(&sync_back),
                        )
                    },
                )
                .await;
            });
        }
        let hurry = wake.clone();
        {
            let (client, crypto) = (client.clone(), crypto.clone());
            let (requests, hurry, elsewhere) = (tx.clone(), wake.clone(), elsewhere.clone());
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop("verify::late", move || {
                    let (client, crypto, unread) = (client.clone(), crypto.clone(), unread.clone());
                    let (requests, hurry) = (requests.clone(), hurry.clone());
                    late::watch(client, crypto, unread, requests, hurry, elsewhere.clone())
                })
                .await;
            });
        }
        {
            let client = client.clone();
            tasks.spawn(async move {
                crate::reply_guard::supervise_background_loop("verify::send_queued", move || {
                    send_queued(client.clone(), wake.clone(), HURRY)
                })
                .await;
            });
        }
        Self {
            client: client.clone(),
            crypto: crypto.clone(),
            events,
            incoming,
            requests: tx,
            looks: Looks::default(),
            elsewhere,
            direct_chats: DirectChats::default(),
            door,
            handlers: vec![from_device, in_room, steps, secrets, undecrypted],
            next_flow: 0,
            running: None,
            tasks,
            refresh,
            own_keys,
            sync_back,
            key_wakes,
            hurry,
            #[cfg(test)]
            key_wait: &KEY_WAIT,
        }
    }

    /// The sync gets answers again: what could not be asked before is asked now.
    pub(in crate::matrix) fn sync_is_back(&self) {
        self.sync_back.tell();
    }

    /// Where the look at this device's own keys tells what it found.
    pub(in crate::matrix) fn own_keys(&self) -> own_keys::Found {
        self.own_keys.clone()
    }

    /// With what the whole session changes its direct chats by.
    pub(in crate::matrix) fn with_direct_chats(mut self, direct_chats: DirectChats) -> Self {
        self.direct_chats = direct_chats;
        self
    }

    /// The first sync of the session is through: from a little later on, new messages
    /// that cannot be decrypted get their key request sent at once.
    pub fn caught_up(&self) {
        if let Ok(mut wakes) = self.key_wakes.lock() {
            wakes.caught_up(Instant::now());
        }
    }

    /// Runs `work` for this session only.
    pub(super) fn spawn(&mut self, work: impl Future<Output = ()> + SendOutsideWasm + 'static) {
        // Forget the ones that are done.
        while self.tasks.try_join_next().is_some() {}
        self.tasks.spawn(work);
    }

    /// The next verification request that arrived. Never ends while the session lasts.
    pub async fn next_incoming(&mut self) -> Incoming {
        match self.incoming.recv().await {
            Some(incoming) => incoming,
            // Cannot happen while the handlers hold senders; wait forever if it does.
            None => pending().await,
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| !r.finished.load(Ordering::SeqCst) && !r.task.is_finished())
    }

    /// This device was verified a moment ago, and the last verification still waits for what
    /// its other device sends it then ([`await_signing_keys`]). (One that is over can be busy
    /// with other things, too.)
    ///
    /// [`await_signing_keys`]: super::signing_keys::await_signing_keys
    pub(super) fn keys_may_come(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.awaits_keys.load(Ordering::SeqCst))
    }

    pub async fn handle(&mut self, command: VerifyCmd) {
        match command {
            VerifyCmd::Request => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                } else {
                    self.launch(None, Target::Own);
                }
            }
            VerifyCmd::RequestDevice { device_id } => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                } else {
                    self.launch(None, Target::Device(device_id.into()));
                }
            }
            VerifyCmd::RequestUser { user_id } => {
                if self.busy() {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "A verification is already running".to_owned(),
                    ));
                    return;
                }
                let Ok(parsed) = matrix_sdk::ruma::UserId::parse(&user_id) else {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "That is not a valid Matrix user ID.".to_owned(),
                    ));
                    return;
                };
                if self.client.user_id() == Some(&*parsed) {
                    let _ = self.events.send(MatrixEvent::ActionFailed(
                        "Use Settings → Encryption to verify your own device.".to_owned(),
                    ));
                    return;
                }
                self.launch(None, Target::User(parsed));
            }
            VerifyCmd::Answer { flow, answer } => match &self.running {
                Some(running) if running.flow == flow => {
                    let _ = running.answers.send(answer);
                }
                // A late click on a verification that is over.
                _ => {}
            },
            VerifyCmd::SetUp { password } => {
                let client = self.client.clone();
                let events = self.events.clone();
                let (refresh, door) = (self.refresh.clone(), self.door.clone());
                self.spawn(async move {
                    let making = own_identity_there(&client, &door, password);
                    set_up(events, refresh, making, refresh_own_keys(&client, &door)).await;
                });
            }
        }
    }

    fn remove_handlers(&mut self) {
        for handler in self.handlers.drain(..) {
            self.client.remove_event_handler(handler);
        }
    }

    /// Ends the session's verification work. A running verification is cancelled
    /// (briefly waiting for the other side to be told), a request that nobody has answered is
    /// left to the user's other devices; everything else stops.
    pub async fn stop(mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            if !running.finished.load(Ordering::SeqCst) {
                let _ = running.answers.send(Answer::Leave);
                let mut task = running.task;
                if rt::timeout(Duration::from_secs(2), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            } else {
                running.task.abort();
            }
        }
        self.tasks.shutdown().await;
    }

    /// Ends verification work locally without sending any cancel request over the
    /// network (used when the session is abandoned after losing tab ownership).
    pub async fn abandon(mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
        self.tasks.shutdown().await;
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        self.remove_handlers();
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
    }
}

#[cfg(test)]
mod tests;
