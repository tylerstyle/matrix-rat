//! Reporting a message to the people who run the server.

use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::EventId;

use crate::matrix::MatrixEvent;
use crate::matrix::answer::answer;
use crate::matrix::reason::explain;
use crate::rt;

/// Reports a message to the server's administrators, and tells what came of it.
pub(in crate::matrix) fn report_content(
    client: Client,
    events: crate::matrix::MatrixEventTx,
    room_id: String,
    event_id: String,
    reason: Option<String>,
) -> impl Future<Output = ()> {
    answer(
        "session::report_content",
        events,
        MatrixEvent::ReportResult,
        Err("Reporting the message failed unexpectedly.".to_owned()),
        async move {
            report_within(
                &client,
                &room_id,
                &event_id,
                reason,
                crate::matrix::requests::STEP,
            )
            .await
        },
    )
}

/// A report, given up after `budget`: the popup waits on it, and the browser's SDK
/// bounds no request.
pub(super) async fn report_within(
    client: &Client,
    room_id: &str,
    event_id: &str,
    reason: Option<String>,
    budget: Duration,
) -> Result<(), String> {
    async {
        let room = crate::matrix::left::known_room(client, room_id)
            .map_err(|_| "Room is no longer available".to_owned())?;
        let event_id = EventId::parse(event_id).map_err(|err| explain(&err))?;
        let clean_reason = reason.and_then(|text| {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        rt::timeout(budget, room.report_content(event_id, clean_reason))
            .await
            .map_err(|_| crate::matrix::requests::TOO_SLOW.to_owned())?
            .map(|_| ())
            .map_err(|err| explain(&err))
    }
    .await
}
