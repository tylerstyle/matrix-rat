//! Which message was the first on a given day, for "jump to date". Newer servers answer that
//! themselves; for the others the room's history is read backwards, a few thousand events at
//! most.
//!
//! The jump to the message that was found is `open_event` in [`super`].

use std::time::Duration;

use matrix_sdk::Room;

use crate::logsafe;
use crate::matrix::DateJumpError;
use crate::rt;
use crate::time::Instant;

/// Total deadline shared between `/timestamp_to_event` and any backward `/messages` fallback.
pub(super) const DATE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Page size and maximum backward pages when falling back to `/messages` on servers without
/// Matrix v1.6 `timestamp_to_event` (e.g. Continuwuity 26.9.4).
const DATE_FALLBACK_PAGE_LIMIT: u32 = 100;

const MAX_DATE_FALLBACK_PAGES: usize = 30;

pub(super) fn is_timestamp_unsupported_http(err: &matrix_sdk::HttpError) -> bool {
    use matrix_sdk::ruma::api::error::{ErrorKind, FromHttpResponseError};
    if let matrix_sdk::HttpError::Cached(inner) = err {
        return is_timestamp_unsupported_http(inner);
    }
    matches!(err.client_api_error_kind(), Some(ErrorKind::Unrecognized))
        || err.as_client_api_error().is_some_and(|api| {
            matches!(api.status_code.as_u16(), 404 | 405) && api.error_kind().is_none()
        })
        || matches!(
            err,
            matrix_sdk::HttpError::Api(boxed)
                if matches!(boxed.as_ref(), FromHttpResponseError::Deserialization(_))
        )
}

fn date_event_info(raw_json: &str) -> Option<(String, u64, bool)> {
    let val: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let event_id = val.get("event_id")?.as_str()?.to_owned();
    let ts = val.get("origin_server_ts")?.as_u64()?;
    let ty = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let is_message_like = matches!(
        ty,
        "m.room.message"
            | "m.room.encrypted"
            | "m.sticker"
            | "m.poll.start"
            | "org.matrix.msc3381.poll.start"
    );
    Some((event_id, ts, is_message_like))
}

pub(super) struct DateFallbackScan {
    ts_ms: u64,
    best_msg: Option<(u64, String)>,
    best_any: Option<(u64, String)>,
}

impl DateFallbackScan {
    fn new(ts_ms: u64) -> Self {
        Self {
            ts_ms,
            best_msg: None,
            best_any: None,
        }
    }

    fn record(slot: &mut Option<(u64, String)>, ev_ts: u64, event_id: String) {
        if slot.as_ref().is_none_or(|(prev_ts, _)| ev_ts <= *prev_ts) {
            *slot = Some((ev_ts, event_id));
        }
    }

    /// Scans every event on one backward `/messages` page, tolerating out-of-order
    /// federated timestamps. Returns `true` only when a non-empty timestamped page had
    /// zero events with `origin_server_ts >= ts_ms`.
    fn scan_page<'a>(&mut self, raw_events: impl IntoIterator<Item = &'a str>) -> bool {
        let mut saw_timestamp = false;
        let mut saw_ge_ts = false;
        for raw_json in raw_events {
            let Some((event_id, ev_ts, is_message_like)) = date_event_info(raw_json) else {
                continue;
            };
            saw_timestamp = true;
            if ev_ts >= self.ts_ms {
                saw_ge_ts = true;
                if is_message_like {
                    Self::record(&mut self.best_msg, ev_ts, event_id.clone());
                }
                Self::record(&mut self.best_any, ev_ts, event_id);
            }
        }
        saw_timestamp && !saw_ge_ts
    }

    fn finish(self) -> Option<String> {
        self.best_msg.or(self.best_any).map(|(_, id)| id)
    }
}

pub(super) async fn event_by_timestamp_messages_fallback(
    room: &Room,
    ts_ms: u64,
    deadline: Instant,
) -> Result<String, DateJumpError> {
    let mut from: Option<String> = None;
    let mut scan = DateFallbackScan::new(ts_ms);

    for _page in 0..MAX_DATE_FALLBACK_PAGES {
        if room.state() != matrix_sdk::RoomState::Joined {
            return Err(DateJumpError::Failed);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                why = %logsafe::TIMED_OUT,
                "could not look up event by timestamp via messages fallback"
            );
            return Err(DateJumpError::Failed);
        }
        let mut options = matrix_sdk::room::MessagesOptions::backward();
        options.limit = matrix_sdk::ruma::UInt::from(DATE_FALLBACK_PAGE_LIMIT);
        options.from = from.clone();

        let resp = match rt::timeout(remaining, room.messages(options)).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                tracing::warn!(
                    why = %logsafe::kind(&err),
                    "could not look up event by timestamp via messages fallback"
                );
                return Err(DateJumpError::Failed);
            }
            Err(_) => {
                tracing::warn!(
                    why = %logsafe::TIMED_OUT,
                    "could not look up event by timestamp via messages fallback"
                );
                return Err(DateJumpError::Failed);
            }
        };

        let all_older = scan.scan_page(resp.chunk.iter().map(|event| event.raw().json().get()));
        if all_older || resp.chunk.is_empty() || resp.end.is_none() || resp.end == from {
            return scan.finish().ok_or(DateJumpError::NotFound);
        }
        from = resp.end;
    }

    Err(DateJumpError::Unsupported)
}

/// The first message at or after `ts`: as the server says, or, where it cannot, by reading back.
pub(super) async fn event_at(
    client: matrix_sdk::Client,
    room: Room,
    ts: matrix_sdk::ruma::UInt,
) -> Result<String, DateJumpError> {
    use matrix_sdk::ruma::api::client::room::get_event_by_timestamp::v1::Request;
    use matrix_sdk::ruma::api::error::ErrorKind;
    let deadline = Instant::now() + DATE_LOOKUP_TIMEOUT;
    let at = matrix_sdk::ruma::MilliSecondsSinceUnixEpoch(ts);
    let asking = client.send(Request::since(room.room_id().to_owned(), at));
    let why = match rt::timeout(DATE_LOOKUP_TIMEOUT, asking).await {
        Ok(Ok(found)) => return Ok(found.event_id.to_string()),
        Ok(Err(err)) if is_timestamp_unsupported_http(&err) => {
            return event_by_timestamp_messages_fallback(&room, ts.into(), deadline).await;
        }
        Ok(Err(err)) if matches!(err.client_api_error_kind(), Some(ErrorKind::NotFound)) => {
            return Err(DateJumpError::NotFound);
        }
        Ok(Err(err)) => logsafe::kind(&err),
        Err(_) => logsafe::TIMED_OUT,
    };
    tracing::warn!(%why, "could not look up event by timestamp");
    Err(DateJumpError::Failed)
}

#[cfg(test)]
mod tests;
