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

use matrix_sdk::event_handler::EventHandlerDropGuard;
use matrix_sdk::notification_settings::{NotificationSettings, RoomNotificationMode};
use matrix_sdk::ruma::events::Mentions;
use matrix_sdk::ruma::events::rtc::notification::NotificationType;
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{EventId, OwnedEventId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomState};
use tokio::sync::watch;

use super::MatrixEvent;
use super::direct::Door;
use super::left::LeftRooms;
use super::notify::is_ignored;
use super::safety::IgnoredSet;
use crate::rt;
use crate::text::sanitize_line;
use crate::time::{SystemTime, UNIX_EPOCH};

/// Notifications older than this when they arrive are history catching up, not live rings.
const FRESH: Duration = Duration::from_secs(120);
/// Maximum allowed skew between `sender_ts` and `origin_server_ts` per MSC4075.
const MAX_SENDER_TS_SKEW_MS: u64 = 20_000;
const CALL_CMD_TIMEOUT: Duration = Duration::from_secs(15);
/// How long it is found out at most who is in the room, and on which devices, before a call there
/// is declined.
const ASKS_FOR: Duration = Duration::from_secs(2);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RtcNotificationAction {
    Ignore,
    NormalNotice { highlight: bool },
    Ring,
}

/// Checks whether an `m.rtc.notification` is still live under MSC4075 (`sender_ts +
/// lifetime`, falling back to `origin_server_ts` beyond 20 s of skew, capped at `FRESH`).
pub(super) fn rtc_notification_is_fresh(
    sender_ts_ms: u64,
    origin_server_ts_ms: u64,
    lifetime: Duration,
    now_ms: u64,
) -> bool {
    let start_ts = if sender_ts_ms.abs_diff(origin_server_ts_ms) > MAX_SENDER_TS_SKEW_MS {
        origin_server_ts_ms
    } else {
        sender_ts_ms
    };
    let lifetime_ms = u64::try_from(lifetime.as_millis())
        .unwrap_or(u64::MAX)
        .min(FRESH.as_millis() as u64);
    lifetime_ms > 0 && now_ms < start_ts.saturating_add(lifetime_ms)
}

/// Decides whether an incoming `m.rtc.notification` should ring, notify normally, or be
/// ignored based on its type, room notification mode, DM status, and mentions.
pub(super) fn classify_rtc_notification(
    notification_type: &NotificationType,
    is_direct: bool,
    mentions: Option<&Mentions>,
    own_user_id: &UserId,
    room_mode: RoomNotificationMode,
) -> RtcNotificationAction {
    if room_mode == RoomNotificationMode::Mute {
        return RtcNotificationAction::Ignore;
    }
    let mentioned = mentions.is_some_and(|m| m.room || m.user_ids.contains(own_user_id));
    match notification_type {
        NotificationType::Ring => {
            if is_direct || mentioned {
                RtcNotificationAction::Ring
            } else {
                RtcNotificationAction::Ignore
            }
        }
        NotificationType::Notification => match room_mode {
            RoomNotificationMode::AllMessages => RtcNotificationAction::NormalNotice {
                highlight: mentioned,
            },
            RoomNotificationMode::MentionsAndKeywordsOnly => {
                if mentioned {
                    RtcNotificationAction::NormalNotice { highlight: true }
                } else {
                    RtcNotificationAction::Ignore
                }
            }
            RoomNotificationMode::Mute => RtcNotificationAction::Ignore,
        },
        _ => RtcNotificationAction::Ignore,
    }
}

/// Coordinates incoming call rings, cross-device decline tracking, and call links.
pub(super) struct Calls {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    ignored: watch::Receiver<IgnoredSet>,
    left: LeftRooms,
    /// Asked before something is sent.
    door: Door,
    caught_up: Arc<AtomicBool>,
    notification_settings: NotificationSettings,
    active_decline: Arc<Mutex<Option<ActiveDeclineWatch>>>,
    tasks: rt::JoinSet<()>,
}

impl Calls {
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        ignored: watch::Receiver<IgnoredSet>,
        left: LeftRooms,
        caught_up_at_start: bool,
        notification_settings: NotificationSettings,
    ) -> Self {
        Self {
            client,
            events,
            ignored,
            left,
            door: Default::default(),
            caught_up: Arc::new(AtomicBool::new(caught_up_at_start)),
            notification_settings,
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

    pub(super) fn with_door(mut self, door: Door) -> Self {
        self.door = door;
        self
    }

    pub(super) fn set_caught_up(&self) {
        self.caught_up.store(true, Ordering::Release);
    }

    /// Registers the session's `m.rtc.notification` listener.
    ///
    /// Captures a [`matrix_sdk::client::WeakClient`] instead of a strong `Client` so the
    /// handler never forms a `Client -> handler -> Client` cycle, and returns an
    /// [`EventHandlerDropGuard`] so unwinding the session unregisters it automatically.
    pub(super) fn register_handler(&self) -> EventHandlerDropGuard {
        let client = self.client.downgrade();
        let events = self.events.clone();
        let ignored = self.ignored.clone();
        let left = self.left.clone();
        let caught_up = self.caught_up.clone();
        let notification_settings = self.notification_settings.clone();
        let active_decline = self.active_decline.clone();

        let handle =
            self.client
                .add_event_handler(move |raw: Raw<AnySyncMessageLikeEvent>, room: Room| {
                    let client = client.clone();
                    let events = events.clone();
                    let ignored = ignored.clone();
                    let left = left.clone();
                    let caught_up = caught_up.clone();
                    let notification_settings = notification_settings.clone();
                    let active_decline = active_decline.clone();
                    async move {
                        if !caught_up.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(client) = client.get() else {
                            return;
                        };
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
                        let Ok(AnySyncMessageLikeEvent::RtcNotification(notify)) =
                            raw.deserialize()
                        else {
                            return;
                        };
                        let Some(orig) = notify.as_original() else {
                            return;
                        };
                        let Some(own_user_id) = client.user_id().map(ToOwned::to_owned) else {
                            return;
                        };
                        if own_user_id == orig.sender {
                            return;
                        }
                        if is_ignored(&client, &ignored, &orig.sender) {
                            return;
                        }
                        let now_ms = u64::try_from(
                            SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis(),
                        )
                        .unwrap_or(u64::MAX);
                        if !rtc_notification_is_fresh(
                            u64::from(orig.content.sender_ts.0),
                            u64::from(orig.origin_server_ts.0),
                            orig.content.lifetime,
                            now_ms,
                        ) {
                            return;
                        }
                        let room_mode =
                            super::manage::notification_mode(&notification_settings, &room)
                                .await
                                .unwrap_or(RoomNotificationMode::AllMessages);
                        let is_direct = room.is_direct().await.unwrap_or(false);
                        let action = classify_rtc_notification(
                            &orig.content.notification_type,
                            is_direct,
                            orig.content.mentions.as_ref(),
                            &own_user_id,
                            room_mode,
                        );
                        if matches!(action, RtcNotificationAction::Ignore) {
                            return;
                        }

                        let room_id = room.room_id().to_string();
                        let room_name = super::names::room_name(&room).await;
                        let caller = super::search::member_name(&room, &orig.sender).await;

                        match action {
                            RtcNotificationAction::Ignore => {}
                            RtcNotificationAction::NormalNotice { highlight } => {
                                let _ = events.send(MatrixEvent::Notice(super::Notice {
                                    room_id,
                                    room: sanitize_line(&room_name),
                                    sender: sanitize_line(&caller),
                                    body: "Started a call".to_owned(),
                                    highlight,
                                    thread: None,
                                }));
                            }
                            RtcNotificationAction::Ring => {
                                let event_id = orig.event_id.to_string();
                                let (guard, mut declines) =
                                    room.subscribe_to_call_decline_events(&orig.event_id);
                                let decline_events = events.clone();
                                let decline_room_id = room_id.clone();
                                let decline_event_id = event_id.clone();
                                let decline_target = orig.event_id.clone();
                                let decline_slot = active_decline.clone();
                                let task =
                                    rt::spawn(async move {
                                        loop {
                                            match declines.recv().await {
                                        Ok(decliner) => {
                                            // Only our own decline (e.g. from another device) stops
                                            // this device's ring; another member declining in a group
                                            // room must not dismiss our banner.
                                            if own_user_id != decliner {
                                                continue;
                                            }
                                            let _ = decline_events.send(
                                                MatrixEvent::CallStoppedRinging {
                                                    room_id: decline_room_id,
                                                    event_id: decline_event_id,
                                                },
                                            );
                                            break;
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(
                                            _,
                                        )) => {
                                            continue;
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                            break;
                                        }
                                    }
                                        }
                                        let finished = {
                                            let mut slot = lock(&decline_slot);
                                            if slot
                                                .as_ref()
                                                .is_some_and(|w| w.event_id == decline_target)
                                            {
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
                        }
                    }
                });
        self.client.event_handler_drop_guard(handle)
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
        let door = self.door.clone();
        self.tasks.spawn(run_guarded_decline_call(
            room_id,
            event_id,
            events,
            async move {
                match rt::timeout(CALL_CMD_TIMEOUT, async {
                    let refused = |blocked| tracing::warn!(?blocked, "could not decline a call");
                    door.check_begin(&room).map_err(refused)?;
                    let content = room.make_decline_call_event(&eid).await.map_err(|_| ())?;
                    // It rings at the caller's until this is out, so the room list is not
                    // waited for. While that is not there, the room's members are asked for,
                    // so who is in the room gets the key all the same.
                    let open = door.before_fast(&room, ASKS_FOR).await;
                    open.map_err(refused)?;
                    let sending = room.send(content).into_future();
                    let sent = door.send(CALL_CMD_TIMEOUT, sending).await;
                    sent.map_err(|_| ())?.map_err(|_| ())?;
                    Ok::<(), ()>(())
                })
                .await
                {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(())) => Err("could not decline call".to_owned()),
                    Err(_) => Err("timed out declining call".to_owned()),
                }
            },
        ));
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
        self.tasks
            .spawn(run_guarded_call_link(room_id, events, async move {
                match rt::timeout(CALL_CMD_TIMEOUT, room.matrix_to_permalink()).await {
                    Ok(Ok(uri)) => checked_matrix_to_url(&uri.to_string())
                        .ok_or_else(|| "invalid matrix.to permalink".to_owned()),
                    Ok(Err(_)) => Err("could not build call link".to_owned()),
                    Err(_) => Err("timed out building call link".to_owned()),
                }
            }));
    }

    pub(super) fn stop(&mut self) {
        self.tasks.abort_all();
        let watch = lock(&self.active_decline).take();
        drop_decline_watch(watch);
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        self.stop();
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

/// Panic-guarded wrapper for `Calls::decline_call`.
async fn run_guarded_decline_call(
    room_id: String,
    event_id: String,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<(), String>>,
) {
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    let event_fail = event_id.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "calls::decline_call",
        async move {
            let result = work.await;
            let _ = events.send(MatrixEvent::CallDeclineResult {
                room_id,
                event_id,
                result,
            });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::CallDeclineResult {
                room_id: room_fail,
                event_id: event_fail,
                result: Err("could not decline call".to_owned()),
            });
        },
    )
    .await;
}

/// Panic-guarded wrapper for `Calls::open_call_link`.
async fn run_guarded_call_link(
    room_id: String,
    events: crate::matrix::MatrixEventTx,
    work: impl std::future::Future<Output = Result<String, String>>,
) {
    let events_fail = events.clone();
    let room_fail = room_id.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "calls::open_call_link",
        async move {
            let result = work.await;
            let _ = events.send(MatrixEvent::CallLink { room_id, result });
        },
        move || {
            let _ = events_fail.send(MatrixEvent::CallLink {
                room_id: room_fail,
                result: Err("could not build call link".to_owned()),
            });
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{owned_user_id, user_id};

    use super::*;
    use crate::matrix::{MatrixCmd, MatrixEvent};

    #[test]
    fn rtc_notification_freshness_respects_skew_fallback_and_lifetime_cap() {
        // Fresh within sender_ts + lifetime, expired at exact boundary and beyond.
        assert!(rtc_notification_is_fresh(
            100_000,
            100_500,
            Duration::from_secs(30),
            129_999
        ));
        assert!(!rtc_notification_is_fresh(
            100_000,
            100_500,
            Duration::from_secs(30),
            130_000
        ));
        assert!(!rtc_notification_is_fresh(
            100_000,
            100_500,
            Duration::from_secs(30),
            140_000
        ));

        // Zero lifetime is never fresh.
        assert!(!rtc_notification_is_fresh(
            100_000,
            100_000,
            Duration::ZERO,
            100_000
        ));

        // 20 s skew boundary: abs_diff == 20_000 uses sender_ts; > 20_000 falls back to origin_server_ts.
        assert!(rtc_notification_is_fresh(
            120_000,
            100_000,
            Duration::from_secs(10),
            125_000
        ));
        assert!(!rtc_notification_is_fresh(
            120_001,
            100_000,
            Duration::from_secs(10),
            125_000
        ));
        assert!(rtc_notification_is_fresh(
            79_999,
            100_000,
            Duration::from_secs(10),
            105_000
        ));

        // Huge lifetime is capped at 120 s (FRESH).
        assert!(rtc_notification_is_fresh(
            100_000,
            100_000,
            Duration::from_secs(3600),
            219_999
        ));
        assert!(!rtc_notification_is_fresh(
            100_000,
            100_000,
            Duration::from_secs(3600),
            220_000
        ));
    }

    #[test]
    fn classify_rtc_notification_respects_type_room_mode_dm_and_mentions() {
        let me = user_id!("@me:example.org");
        let bob = owned_user_id!("@bob:example.org");
        let user_mention = Mentions::with_user_ids([me.to_owned()]);
        let other_mention = Mentions::with_user_ids([bob]);
        let room_mention = Mentions::with_room_mention();

        // Muted rooms never ring and never notify.
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                true,
                Some(&user_mention),
                me,
                RoomNotificationMode::Mute,
            ),
            RtcNotificationAction::Ignore
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Notification,
                true,
                Some(&room_mention),
                me,
                RoomNotificationMode::Mute,
            ),
            RtcNotificationAction::Ignore
        );

        // Ring: DM or explicit/room mention rings; unmentioned group room ignores.
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                true,
                None,
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::Ring
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                false,
                None,
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::Ignore
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                false,
                Some(&other_mention),
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::Ignore
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                false,
                Some(&user_mention),
                me,
                RoomNotificationMode::MentionsAndKeywordsOnly,
            ),
            RtcNotificationAction::Ring
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Ring,
                false,
                Some(&room_mention),
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::Ring
        );

        // Notification: never rings; respects AllMessages / MentionsAndKeywordsOnly / Mute.
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Notification,
                true,
                None,
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::NormalNotice { highlight: false }
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Notification,
                false,
                Some(&user_mention),
                me,
                RoomNotificationMode::AllMessages,
            ),
            RtcNotificationAction::NormalNotice { highlight: true }
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Notification,
                false,
                None,
                me,
                RoomNotificationMode::MentionsAndKeywordsOnly,
            ),
            RtcNotificationAction::Ignore
        );
        assert_eq!(
            classify_rtc_notification(
                &NotificationType::Notification,
                false,
                Some(&room_mention),
                me,
                RoomNotificationMode::MentionsAndKeywordsOnly,
            ),
            RtcNotificationAction::NormalNotice { highlight: true }
        );

        // Unknown notification_type is ignored.
        let custom = NotificationType::from("org.example.custom");
        assert_eq!(
            classify_rtc_notification(&custom, true, None, me, RoomNotificationMode::AllMessages),
            RtcNotificationAction::Ignore
        );
    }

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

    /// The list of who is ignored comes in the same answer as the call, and the tracker has
    /// not taken it in.
    #[tokio::test]
    async fn a_call_that_comes_with_the_word_that_its_caller_is_ignored_does_not_ring() {
        use super::super::spaces::fake;
        use serde_json::json;

        let bob = crate::matrix::left::testing::BOB;
        for ignores in [false, true] {
            let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let now_ms = u64::try_from(since.as_millis()).unwrap();
            let mut room = fake::joined(false, vec![]);
            room["timeline"]["events"] = json!([{
                "type": "m.rtc.notification",
                "event_id": "$ring",
                "sender": bob,
                "origin_server_ts": now_ms,
                "content": {
                    "sender_ts": now_ms,
                    "lifetime": 30_000,
                    "notification_type": "ring",
                    "m.mentions": { "user_ids": [fake::ME] },
                },
            }]);
            let mut news = json!({
                "next_batch": "s2",
                "rooms": { "join": { "!r:localhost": room } },
            });
            if ignores {
                let content = json!({ "ignored_users": { bob: {} } });
                news["account_data"] =
                    json!({ "events": [{ "type": "m.ignored_user_list", "content": content }] });
            }
            let news = news.to_string();
            let syncs = std::sync::atomic::AtomicUsize::new(0);
            let server = fake::Server::answering(
                json!({}),
                Box::new(move |request| {
                    let second = request.path.ends_with("/sync")
                        && syncs.fetch_add(1, Ordering::SeqCst) == 1;
                    second.then(|| fake::Reply::Json(news.clone()))
                }),
            )
            .await;
            let client = fake::client(&server).await;
            let (events, mut said) = crate::matrix::matrix_event_channel();
            let (_nobody, ignored) = watch::channel(IgnoredSet::default());
            let calls = Calls::new(
                client.clone(),
                events,
                ignored,
                LeftRooms::default(),
                true,
                client.notification_settings().await,
            );
            let _handler = calls.register_handler();
            client.sync_once(Default::default()).await.unwrap();
            match said.try_recv() {
                Ok(MatrixEvent::CallRinging(call)) if !ignores => {
                    assert_eq!(call.event_id, "$ring");
                }
                Err(_) if ignores => {}
                other => panic!("ignores: {ignores}, {other:?}"),
            }
        }
    }

    /// Panics inside call decline and call link tasks emit error
    /// replies so call controls never stay stuck.
    #[tokio::test]
    async fn panicking_call_tasks_emit_error_fallbacks() {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        super::run_guarded_decline_call("!r:x".to_owned(), "$ev".to_owned(), tx.clone(), async {
            panic!("synthetic decline_call panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::CallDeclineResult {
                ref room_id,
                ref event_id,
                result: Err(_),
            }) if room_id == "!r:x" && event_id == "$ev"
        ));

        super::run_guarded_call_link("!r:x".to_owned(), tx, async {
            panic!("synthetic open_call_link panic");
        })
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(MatrixEvent::CallLink {
                ref room_id,
                result: Err(_),
            }) if room_id == "!r:x"
        ));
    }
}
