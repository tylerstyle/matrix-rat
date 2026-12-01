//! MatrixRTC / call notifications, decline handling, and verified `matrix.to` links.
//!
//! No media or WebRTC runs here: active room calls come from `m.call.member` /
//! `org.matrix.msc3401.call.member` state via the SDK, incoming rings come from
//! `m.rtc.notification` (with decline-event watching across devices), and opening a call
//! hands the room's own `matrix.to` permalink to the OS or browser.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use matrix_sdk::event_handler::{EventHandlerDropGuard, EventHandlerHandle};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, RoomId};
use matrix_sdk::{Client, Room, RoomState};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::MatrixEvent;
use super::left::LeftRooms;
use super::safety::{IgnoredSet, is_ignored_in};
use crate::rt;
use crate::text::sanitize_line;
use crate::time::{SystemTime, UNIX_EPOCH};

/// Notifications older than this when they arrive are history catching up, not live rings.
const FRESH: Duration = Duration::from_secs(120);
const CALL_CMD_TIMEOUT: Duration = Duration::from_secs(15);

/// An incoming call ringing from `m.rtc.notification`.
#[derive(Clone, PartialEq, Eq)]
pub struct RingingCall {
    pub room_id: String,
    pub room_name: String,
    pub caller: String,
    pub event_id: String,
}

/// Hand-written: room IDs, room names, caller names, and event IDs stay out of logs.
impl fmt::Debug for RingingCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RingingCall")
            .field("has_event_id", &(!self.event_id.is_empty()))
            .finish()
    }
}

/// Accepts only verified `https://matrix.to/#/...` permalinks without control characters.
pub fn checked_matrix_to_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed.strip_prefix("https://matrix.to/#/")?;
    if rest.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

struct ActiveDeclineWatch {
    event_id: OwnedEventId,
    guard: EventHandlerDropGuard,
    abort: rt::AbortHandle,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn drop_decline_watch(watch: Option<ActiveDeclineWatch>) {
    if let Some(watch) = watch {
        watch.abort.abort();
        drop(watch.guard);
    }
}

/// Coordinates incoming call rings, cross-device decline tracking, and call links.
pub(super) struct Calls {
    client: Client,
    events: UnboundedSender<MatrixEvent>,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
    caught_up: Arc<AtomicBool>,
    active_decline: Arc<Mutex<Option<ActiveDeclineWatch>>>,
    tasks: rt::JoinSet<()>,
}

impl Calls {
    pub(super) fn new(
        client: Client,
        events: UnboundedSender<MatrixEvent>,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
        caught_up_at_start: bool,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            caught_up: Arc::new(AtomicBool::new(caught_up_at_start)),
            #[cfg_attr(
                target_family = "wasm",
                expect(
                    clippy::arc_with_non_send_sync,
                    reason = "the browser runs on one thread; EventHandlerDropGuard holds Client (JS handles) that are not Send, while natively the Arc is shared between tasks"
                )
            )]
            active_decline: Arc::new(Mutex::new(None)),
            tasks: rt::JoinSet::new(),
        }
    }

    pub(super) fn set_caught_up(&self) {
        self.caught_up.store(true, Ordering::Release);
    }

    /// Registers the session's `m.rtc.notification` listener.
    pub(super) fn register_handler(&self) -> EventHandlerHandle {
        let client = self.client.clone();
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let left = self.left.clone();
        let caught_up = self.caught_up.clone();
        let active_decline = self.active_decline.clone();

        self.client
            .add_event_handler(move |raw: Raw<AnySyncMessageLikeEvent>, room: Room| {
                let client = client.clone();
                let events = events.clone();
                let ignored = ignored.clone();
                let left = left.clone();
                let caught_up = caught_up.clone();
                let active_decline = active_decline.clone();
                async move {
                    if !caught_up.load(Ordering::Acquire) {
                        return;
                    }
                    if room.state() != RoomState::Joined || left.gone(&room) {
                        return;
                    }
                    let Ok(Some(ev_type)) = raw.get_field::<String>("type") else {
                        return;
                    };
                    if ev_type != "m.rtc.notification"
                        && ev_type != "org.matrix.msc4075.rtc.notification"
                    {
                        return;
                    }
                    let Ok(AnySyncMessageLikeEvent::RtcNotification(notify)) = raw.deserialize()
                    else {
                        return;
                    };
                    let Some(orig) = notify.as_original() else {
                        return;
                    };
                    if client.user_id() == Some(orig.sender.as_ref()) {
                        return;
                    }
                    if is_ignored_in(&ignored, &orig.sender) {
                        return;
                    }
                    let sent = UNIX_EPOCH + Duration::from_millis(orig.origin_server_ts.0.into());
                    let age = SystemTime::now().duration_since(sent).unwrap_or_default();
                    if age > FRESH {
                        return;
                    }

                    let room_id = room.room_id().to_string();
                    let event_id = orig.event_id.to_string();
                    let room_name = match room.cached_display_name() {
                        Some(name) => name.to_string(),
                        None => room
                            .display_name()
                            .await
                            .map(|name| name.to_string())
                            .unwrap_or_else(|_| room_id.clone()),
                    };
                    let caller = super::search::member_name(&room, &orig.sender).await;

                    let (guard, mut declines) =
                        room.subscribe_to_call_decline_events(&orig.event_id);
                    let decline_events = events.clone();
                    let decline_room_id = room_id.clone();
                    let decline_event_id = event_id.clone();
                    let decline_target = orig.event_id.clone();
                    let decline_slot = active_decline.clone();
                    let own_user_id = client.user_id().map(ToOwned::to_owned);
                    let task = rt::spawn(async move {
                        loop {
                            match declines.recv().await {
                                Ok(decliner) => {
                                    // Only our own decline (e.g. from another device) stops
                                    // this device's ring; another member declining in a group
                                    // room must not dismiss our banner.
                                    if own_user_id.as_deref() != Some(decliner.as_ref()) {
                                        continue;
                                    }
                                    let _ = decline_events.send(MatrixEvent::CallStoppedRinging {
                                        room_id: decline_room_id,
                                        event_id: decline_event_id,
                                    });
                                    break;
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                    continue;
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            }
                        }
                        let finished = {
                            let mut slot = lock(&decline_slot);
                            if slot.as_ref().is_some_and(|w| w.event_id == decline_target) {
                                slot.take()
                            } else {
                                None
                            }
                        };
                        if let Some(watch) = finished {
                            drop(watch.guard);
                        }
                    });
                    let previous = lock(&active_decline).replace(ActiveDeclineWatch {
                        event_id: orig.event_id.clone(),
                        guard,
                        abort: task.abort_handle(),
                    });
                    drop_decline_watch(previous);

                    let _ = events.send(MatrixEvent::CallRinging(RingingCall {
                        room_id,
                        room_name: sanitize_line(&room_name),
                        caller: sanitize_line(&caller),
                        event_id,
                    }));
                }
            })
    }

    pub(super) fn decline_call(&mut self, room_id: String, event_id: String) {
        while self.tasks.try_join_next().is_some() {}
        let Ok(rid) = RoomId::parse(&room_id) else {
            let _ = self.events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result: Err("invalid room id".to_owned()),
            });
            return;
        };
        let Ok(eid) = EventId::parse(&event_id) else {
            let _ = self.events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result: Err("invalid event id".to_owned()),
            });
            return;
        };
        let stale = {
            let mut slot = lock(&self.active_decline);
            if slot.as_ref().is_some_and(|w| w.event_id == eid) {
                slot.take()
            } else {
                None
            }
        };
        drop_decline_watch(stale);
        let Some(room) = self
            .client
            .get_room(&rid)
            .filter(|r| r.state() == RoomState::Joined && !self.left.gone(r))
        else {
            let _ = self.events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result: Err("room is not joined".to_owned()),
            });
            return;
        };
        let events = self.events.clone();
        self.tasks.spawn(async move {
            let result = match rt::timeout(CALL_CMD_TIMEOUT, async {
                let content = room.make_decline_call_event(&eid).await.map_err(|_| ())?;
                room.send(content).await.map_err(|_| ())?;
                Ok::<(), ()>(())
            })
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(())) => Err("could not decline call".to_owned()),
                Err(_) => Err("timed out declining call".to_owned()),
            };
            let _ = events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result,
            });
        });
    }

    pub(super) fn open_call_link(&mut self, room_id: String) {
        while self.tasks.try_join_next().is_some() {}
        let Ok(rid) = RoomId::parse(&room_id) else {
            let _ = self.events.send(MatrixEvent::CallLink {
                room_id,
                result: Err("invalid room id".to_owned()),
            });
            return;
        };
        let Some(room) = self
            .client
            .get_room(&rid)
            .filter(|r| r.state() == RoomState::Joined && !self.left.gone(r))
        else {
            let _ = self.events.send(MatrixEvent::CallLink {
                room_id,
                result: Err("room is not joined".to_owned()),
            });
            return;
        };
        let events = self.events.clone();
        self.tasks.spawn(async move {
            let result = match rt::timeout(CALL_CMD_TIMEOUT, room.matrix_to_permalink()).await {
                Ok(Ok(uri)) => checked_matrix_to_url(&uri.to_string())
                    .ok_or_else(|| "invalid matrix.to permalink".to_owned()),
                Ok(Err(_)) => Err("could not build call link".to_owned()),
                Err(_) => Err("timed out building call link".to_owned()),
            };
            let _ = events.send(MatrixEvent::CallLink { room_id, result });
        });
    }

    pub(super) fn stop(&mut self) {
        self.tasks.abort_all();
        let watch = lock(&self.active_decline).take();
        drop_decline_watch(watch);
    }
}

/// Checks whether a timeline event is an `m.rtc.notification` so `notify.rs` leaves
/// live call notices to `Calls` / `MatrixEvent::CallRinging`.
pub(super) fn is_rtc_notification(event: &AnySyncTimelineEvent) -> bool {
    matches!(
        event,
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RtcNotification(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    #[test]
    fn checked_matrix_to_url_accepts_only_matrix_to_permalinks() {
        assert_eq!(
            checked_matrix_to_url("https://matrix.to/#/!abc:example.org"),
            Some("https://matrix.to/#/!abc:example.org".to_owned())
        );
        assert_eq!(
            checked_matrix_to_url("  https://matrix.to/#/#room:example.org?via=example.org  "),
            Some("https://matrix.to/#/#room:example.org?via=example.org".to_owned())
        );
        assert_eq!(checked_matrix_to_url("https://matrix.to/#/"), None);
        assert_eq!(checked_matrix_to_url("https://matrix.to/"), None);
        assert_eq!(
            checked_matrix_to_url("http://matrix.to/#/!abc:example.org"),
            None
        );
        assert_eq!(checked_matrix_to_url("javascript:alert(1)"), None);
        assert_eq!(
            checked_matrix_to_url("https://evil.example/#/!abc:example.org"),
            None
        );
        assert_eq!(
            checked_matrix_to_url("https://matrix.to/#/!abc:example.org\n"),
            Some("https://matrix.to/#/!abc:example.org".to_owned())
        );
        assert_eq!(
            checked_matrix_to_url("https://matrix.to/#/!abc\x07:example.org"),
            None
        );
    }

    #[test]
    fn ringing_call_and_matrix_call_variants_redact_debug() {
        let ring = RingingCall {
            room_id: "!secret-room:example.org".to_owned(),
            room_name: "Top Secret Room".to_owned(),
            caller: "Alice Secret".to_owned(),
            event_id: "$secret-event:example.org".to_owned(),
        };
        let ring_dbg = format!("{ring:?}");
        assert!(ring_dbg.contains("has_event_id: true"), "{ring_dbg}");
        assert!(!ring_dbg.contains("secret-room"), "{ring_dbg}");
        assert!(!ring_dbg.contains("Top Secret"), "{ring_dbg}");
        assert!(!ring_dbg.contains("Alice"), "{ring_dbg}");
        assert!(!ring_dbg.contains("secret-event"), "{ring_dbg}");

        let cmd_decline = MatrixCmd::DeclineCall {
            room_id: "!secret-room:example.org".to_owned(),
            event_id: "$secret-event:example.org".to_owned(),
        };
        let cmd_decline_dbg = format!("{cmd_decline:?}");
        assert!(
            !cmd_decline_dbg.contains("secret-room"),
            "{cmd_decline_dbg}"
        );
        assert!(
            !cmd_decline_dbg.contains("secret-event"),
            "{cmd_decline_dbg}"
        );
        assert!(cmd_decline.describe().contains("!secret-room:example.org"));
        assert!(!cmd_decline.describe().contains("secret-event"));

        let cmd_link = MatrixCmd::OpenCallLink {
            room_id: "!secret-room:example.org".to_owned(),
        };
        let cmd_link_dbg = format!("{cmd_link:?}");
        assert!(!cmd_link_dbg.contains("secret-room"), "{cmd_link_dbg}");
        assert!(cmd_link.describe().contains("!secret-room:example.org"));

        let ev_ring = MatrixEvent::CallRinging(ring);
        let ev_ring_dbg = format!("{ev_ring:?}");
        assert!(!ev_ring_dbg.contains("secret-room"), "{ev_ring_dbg}");
        assert!(!ev_ring_dbg.contains("Top Secret"), "{ev_ring_dbg}");
        assert!(!ev_ring_dbg.contains("Alice"), "{ev_ring_dbg}");
        assert!(!ev_ring_dbg.contains("secret-event"), "{ev_ring_dbg}");
        assert!(ev_ring.describe().contains("!secret-room:example.org"));
        assert!(!ev_ring.describe().contains("secret-event"));

        let ev_stopped = MatrixEvent::CallStoppedRinging {
            room_id: "!secret-room:example.org".to_owned(),
            event_id: "$secret-event:example.org".to_owned(),
        };
        let ev_stopped_dbg = format!("{ev_stopped:?}");
        assert!(!ev_stopped_dbg.contains("secret-room"), "{ev_stopped_dbg}");
        assert!(!ev_stopped_dbg.contains("secret-event"), "{ev_stopped_dbg}");
        assert!(ev_stopped.describe().contains("!secret-room:example.org"));

        let ev_decline_res = MatrixEvent::CallDeclineResult {
            room_id: "!secret-room:example.org".to_owned(),
            event_id: "$secret-event:example.org".to_owned(),
            result: Err("raw error secret-detail".to_owned()),
        };
        let ev_decline_res_dbg = format!("{ev_decline_res:?}");
        assert!(
            ev_decline_res_dbg.contains("ok: false"),
            "{ev_decline_res_dbg}"
        );
        assert!(
            !ev_decline_res_dbg.contains("secret-room"),
            "{ev_decline_res_dbg}"
        );
        assert!(
            !ev_decline_res_dbg.contains("secret-event"),
            "{ev_decline_res_dbg}"
        );
        assert!(
            !ev_decline_res_dbg.contains("secret-detail"),
            "{ev_decline_res_dbg}"
        );

        let ev_link = MatrixEvent::CallLink {
            room_id: "!secret-room:example.org".to_owned(),
            result: Ok("https://matrix.to/#/!secret-room:example.org".to_owned()),
        };
        let ev_link_dbg = format!("{ev_link:?}");
        assert!(ev_link_dbg.contains("ok: true"), "{ev_link_dbg}");
        assert!(!ev_link_dbg.contains("matrix.to"), "{ev_link_dbg}");
        assert!(!ev_link_dbg.contains("secret-room"), "{ev_link_dbg}");
        assert!(ev_link.describe().contains("!secret-room:example.org"));
        assert!(!ev_link.describe().contains("matrix.to"));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn active_room_call_and_open_call_link_against_server() {
        use std::panic::AssertUnwindSafe;

        use futures::FutureExt;
        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::ruma::events::AnyStateEventContent;
        use matrix_sdk::ruma::events::call::member::{
            ActiveFocus, ActiveLivekitFocus, Application, CallApplicationContent,
            CallMemberEventContent, CallMemberStateKey, CallScope, Focus,
        };
        use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId, RoomId, device_id};

        use crate::matrix::manage::tests::{ServerWorker, test_server_and_accounts};
        use crate::matrix::manage::{ManageCmd, ManageEvent};

        let (hs, alice_user, alice_pass, _, _) = test_server_and_accounts();
        let mut alice = ServerWorker::login("calls-alice", &hs, &alice_user, &alice_pass).await;
        let mut cleanup_rooms = Vec::new();

        let helper = Client::builder().homeserver_url(&hs).build().await.unwrap();
        helper
            .matrix_auth()
            .login_username(&alice_user, &alice_pass)
            .initial_device_display_name("matrix-rat calls test helper")
            .send()
            .await
            .unwrap();

        let outcome = AssertUnwindSafe(async {
            let tag = std::process::id();
            alice.manage(ManageCmd::Create {
                request: 1,
                name: format!("matrix-rat call {tag}"),
                topic: None,
                alias: None,
                encrypted: false,
            });
            let room_id = loop {
                if let MatrixEvent::Manage(ManageEvent::Opened { result, .. }) =
                    tokio::time::timeout(Duration::from_secs(30), alice.events.recv())
                        .await
                        .expect("timed out waiting for room creation")
                        .expect("worker stopped")
                {
                    break result.expect("room creation failed");
                }
            };
            cleanup_rooms.push(room_id.clone());

            // Wait for initial Rooms update containing the created room.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Rooms(rooms)) = alice.events.recv().await
                        && rooms
                            .iter()
                            .any(|r| r.id == room_id && r.call_participants == 0)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for created room in Rooms");

            // Sync helper client and send a valid m.call.member state event.
            helper.sync_once(SyncSettings::default()).await.unwrap();
            let rid = RoomId::parse(&room_id).unwrap();
            let helper_room = helper.get_room(&rid).expect("helper sees created room");
            let uid: OwnedUserId = alice.user_id.as_str().try_into().unwrap();
            let state_key = CallMemberStateKey::new(uid, Some("CALLTEST_m.call".to_owned()), true);
            let content = CallMemberEventContent::new(
                Application::Call(CallApplicationContent::new(String::new(), CallScope::Room)),
                device_id!("CALLTEST").to_owned(),
                ActiveFocus::Livekit(ActiveLivekitFocus::new()),
                vec![Focus::livekit("https://livekit.example.org".to_owned())],
                Some(MilliSecondsSinceUnixEpoch::now()),
                Some(Duration::from_secs(3600)),
            );
            let raw_content: Raw<AnyStateEventContent> =
                Raw::from_json_string(serde_json::to_string(&content).unwrap()).unwrap();
            helper_room
                .send_state_event_raw("m.call.member", state_key.as_ref(), raw_content)
                .await
                .unwrap();

            // Verify MatrixEvent::Rooms updates with call_participants >= 1.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Rooms(rooms)) = alice.events.recv().await
                        && rooms
                            .iter()
                            .any(|r| r.id == room_id && r.call_participants >= 1)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for call_participants >= 1");

            // Verify OpenCallLink returns a verified https://matrix.to/#/ permalink.
            alice.handle.send(MatrixCmd::OpenCallLink {
                room_id: room_id.clone(),
            });
            let link = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if let Some(MatrixEvent::CallLink {
                        room_id: id,
                        result,
                    }) = alice.events.recv().await
                        && id == room_id
                    {
                        break result;
                    }
                }
            })
            .await
            .expect("timed out waiting for CallLink")
            .expect("CallLink failed");
            assert!(
                link.starts_with("https://matrix.to/#/"),
                "unexpected call link: {link}"
            );

            // Clear the m.call.member state event with `{}` and verify call_participants returns to 0.
            let empty_content: Raw<AnyStateEventContent> =
                Raw::from_json_string("{}".to_owned()).unwrap();
            helper_room
                .send_state_event_raw("m.call.member", state_key.as_ref(), empty_content)
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    if let Some(MatrixEvent::Rooms(rooms)) = alice.events.recv().await
                        && rooms
                            .iter()
                            .any(|r| r.id == room_id && r.call_participants == 0)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("timed out waiting for call_participants to return to 0");
        })
        .catch_unwind()
        .await;

        let _ = helper.matrix_auth().logout().await;
        alice.cleanup(&cleanup_rooms).await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}
