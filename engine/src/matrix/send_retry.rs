//! A room's send queue that a passing failure stopped is started again (C5-6).
//!
//! On a 5xx, a 429 or a lost connection the SDK keeps the message and stops that room's
//! queue. Only the sync coming back after it was down, a nudge, or the user's Enter on
//! the message started it again; while the sync answered all along, the message stayed
//! "not sent" until the user did something. Here the room's queue is started again after
//! a pause that grows with each failure in a row in that room (5 s up to a minute), once
//! a sync has answered since the failure: a server that answers no sync takes no message
//! either, and when its sync is back the session loop starts every queue again anyway.

use std::collections::HashMap;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::OwnedRoomId;
use tokio::sync::broadcast::error::RecvError;

use crate::rt;
use crate::time::Instant;

/// The pauses before a room's queue is started again, by the failures in a row there.
const PAUSES: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
];

/// A failure this long after the room's last one starts a new row.
const QUIET: Duration = Duration::from_secs(120);

/// The task that starts the queues again; it ends with the session (dropped) or when the
/// SDK's error channel closes.
pub(super) struct SendRetry {
    task: rt::AbortHandle,
}

impl Drop for SendRetry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SendRetry {
    pub(super) fn start(client: Client) -> Self {
        Self::start_with(client, &PAUSES)
    }

    /// [`Self::start`] with other pauses (the tests' are short).
    fn start_with(client: Client, pauses: &'static [Duration]) -> Self {
        let task = rt::spawn(async move {
            // A panic here only ends the restarts: the session loop still starts every
            // queue again when the sync comes back, as before.
            if crate::crash::catch_unwind_future(run(client, pauses))
                .await
                .is_err()
            {
                tracing::warn!("the send-queue restarts stopped after a panic");
            }
        });
        Self {
            task: task.abort_handle(),
        }
    }
}

/// What is known of a room whose queue stopped.
struct Row {
    /// Failures in a row.
    failures: usize,
    /// When the last one came.
    failed_at: Instant,
    /// When its queue is to be started again, if it waits for that.
    due: Option<Instant>,
}

async fn run(client: Client, pauses: &'static [Duration]) {
    let mut errors = client.send_queue().subscribe_errors();
    let mut rows: HashMap<OwnedRoomId, Row> = HashMap::new();
    let mut beat = std::pin::pin!(client.wait_for_sync());
    let mut answered_at: Option<Instant> = None;
    loop {
        let next = rows.values().filter_map(|row| row.due).min();
        tokio::select! {
            error = errors.recv() => match error {
                Ok(error) if error.is_recoverable => {
                    let now = Instant::now();
                    let row = rows.entry(error.room_id).or_insert(Row {
                        failures: 0,
                        failed_at: now,
                        due: None,
                    });
                    if now.saturating_duration_since(row.failed_at) >= QUIET {
                        row.failures = 0;
                    }
                    row.failures += 1;
                    row.failed_at = now;
                    let pause = pauses
                        .get(row.failures.saturating_sub(1))
                        .or(pauses.last())
                        .copied()
                        .unwrap_or_default();
                    row.due = Some(now + pause);
                    tracing::debug!(failures = row.failures, pause_s = pause.as_secs(), "a room's send queue stopped");
                }
                // Not recoverable: the message waits for the user (Enter or Del).
                Ok(_) => {}
                // Some were missed: the rooms whose queue stands still are seen to as if
                // each had failed once more.
                Err(RecvError::Lagged(_)) => {
                    let now = Instant::now();
                    for room in client.joined_rooms() {
                        if room.send_queue().is_enabled() {
                            continue;
                        }
                        let row = rows.entry(room.room_id().to_owned()).or_insert(Row {
                            failures: 0,
                            failed_at: now,
                            due: None,
                        });
                        row.failures += 1;
                        row.failed_at = now;
                        row.due = Some(now + pauses.last().copied().unwrap_or_default());
                    }
                }
                Err(RecvError::Closed) => break,
            },
            () = &mut beat => {
                beat.set(client.wait_for_sync());
                let now = Instant::now();
                answered_at = Some(now);
                restart_due(&client, &mut rows, now, answered_at);
            }
            () = super::until(next) => {
                restart_due(&client, &mut rows, Instant::now(), answered_at);
            }
        }
        // Rows of rooms long quiet go (the map stays as small as the rooms that fail).
        let now = Instant::now();
        rows.retain(|_, row| {
            row.due.is_some() || now.saturating_duration_since(row.failed_at) < QUIET
        });
    }
}

/// Starts the queues whose pause is over, of rooms where a sync answered after the
/// failure; the others wait for the next answer.
fn restart_due(
    client: &Client,
    rows: &mut HashMap<OwnedRoomId, Row>,
    now: Instant,
    answered_at: Option<Instant>,
) {
    for (room_id, row) in rows.iter_mut() {
        let Some(due) = row.due else { continue };
        if due > now || answered_at.is_none_or(|answered| answered < row.failed_at) {
            continue;
        }
        row.due = None;
        if let Some(room) = client.get_room(room_id)
            && !room.send_queue().is_enabled()
        {
            tracing::info!(
                failures = row.failures,
                "starting a room's send queue again"
            );
            room.send_queue().set_enabled(true);
        }
    }
}

/// The text of a message that could not be sent: `reason`, and when the failure may pass,
/// that it is tried again by itself (the queue is started again, here or when the sync
/// is back).
pub(super) fn send_error(reason: String, recoverable: bool) -> String {
    if recoverable {
        format!("{reason} · trying again")
    } else {
        reason
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use serde_json::json;

    use super::SendRetry;
    use crate::matrix::spaces::fake;

    /// C5-6: a message whose sending failed in a way that may pass (a 502) is sent by
    /// itself once the pause is over and a sync has answered since; before, the room's
    /// queue stayed stopped while the sync was fine, and the message "not sent" until the
    /// user pressed Enter on it. Without a sync answering it waits.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_that_failed_on_a_passing_error_is_sent_again_once_the_sync_answers() {
        static PAUSES: [Duration; 1] = [Duration::from_millis(300)];
        let rooms = json!({ "join": { "!r:localhost": fake::joined(false, vec![]) } });
        let sends = Arc::new(AtomicUsize::new(0));
        let counted = sends.clone();
        let server = fake::Server::answering(
            rooms,
            Box::new(move |request| {
                // Not encrypted (the sync of the stand-in says nothing of it).
                if request.method == "GET" && request.path.contains("/state/m.room.encryption") {
                    return Some(fake::Reply::Status(
                        404,
                        r#"{"errcode":"M_NOT_FOUND","error":"no such state"}"#.to_owned(),
                    ));
                }
                // The send queue tries three times (`RequestConfig::short_retry`):
                // all three fail.
                (request.method == "PUT" && request.path.contains("/send/")).then(|| {
                    if counted.fetch_add(1, Ordering::SeqCst) < 3 {
                        fake::Reply::Status(
                            502,
                            r#"{"errcode":"M_UNKNOWN","error":"bad gateway"}"#.to_owned(),
                        )
                    } else {
                        fake::Reply::Json(r#"{"event_id":"$sent"}"#.to_owned())
                    }
                })
            }),
        )
        .await;
        let client = fake::client(&server).await;
        let _retry = SendRetry::start_with(client.clone(), &PAUSES);
        let room = client
            .get_room(<&matrix_sdk::ruma::RoomId>::try_from("!r:localhost").unwrap())
            .unwrap();
        room.send_queue()
            .send(RoomMessageEventContent::text_plain("hello").into())
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(15), async {
            while room.send_queue().is_enabled() || sends.load(Ordering::SeqCst) < 3 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the 502 stops the room's queue");
        // The pause is over, but no sync answered since: it waits.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!room.send_queue().is_enabled());
        assert_eq!(sends.load(Ordering::SeqCst), 3);

        client.sync_once(SyncSettings::default()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while sends.load(Ordering::SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("sent again once a sync answered");
        assert!(room.send_queue().is_enabled());
    }

    #[test]
    fn a_failure_that_may_pass_says_it_is_tried_again() {
        assert_eq!(
            super::send_error("the server could not be reached".into(), true),
            "the server could not be reached · trying again"
        );
        assert_eq!(
            super::send_error("not allowed in this room".into(), false),
            "not allowed in this room"
        );
    }
}
