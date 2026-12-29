use std::time::Duration;

use crate::matrix::rooms::tests::{fake_client_with_cache, live_timelines_of};

#[test]
fn is_timestamp_unsupported_http_classifies_http_errors() {
    use crate::matrix::rooms::is_timestamp_unsupported_http;
    use matrix_sdk::HttpError;
    use matrix_sdk::reqwest::StatusCode;
    use matrix_sdk::ruma::api::error::{
        ErrorBody, ErrorKind, FromHttpResponseError, StandardErrorBody,
    };

    let unrecognized = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::NOT_FOUND,
            ErrorBody::Standard(StandardErrorBody::new(
                ErrorKind::Unrecognized,
                "unrecognized".to_owned(),
            )),
        )),
    ));
    assert!(is_timestamp_unsupported_http(&unrecognized));

    let bare_404 = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::NOT_FOUND,
            ErrorBody::Json(serde_json::json!({})),
        )),
    ));
    assert!(is_timestamp_unsupported_http(&bare_404));

    let bare_405 = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::METHOD_NOT_ALLOWED,
            ErrorBody::Json(serde_json::json!({})),
        )),
    ));
    assert!(is_timestamp_unsupported_http(&bare_405));

    let html_404 = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::NOT_FOUND,
            ErrorBody::NotJson {
                bytes: b"<html>404</html>".as_slice().into(),
                deserialization_error: std::sync::Arc::new(
                    serde_json::from_str::<serde_json::Value>("<html>").unwrap_err(),
                ),
            },
        )),
    ));
    assert!(is_timestamp_unsupported_http(&html_404));

    let deser = HttpError::from(
        FromHttpResponseError::<matrix_sdk::RumaApiError>::Deserialization(
            serde_json::from_str::<serde_json::Value>("<html>")
                .unwrap_err()
                .into(),
        ),
    );
    assert!(is_timestamp_unsupported_http(&deser));

    let not_found = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::NOT_FOUND,
            ErrorBody::Standard(StandardErrorBody::new(
                ErrorKind::NotFound,
                "not found".to_owned(),
            )),
        )),
    ));
    assert!(!is_timestamp_unsupported_http(&not_found));

    let forbidden = HttpError::from(FromHttpResponseError::Server(
        matrix_sdk::RumaApiError::MatrixError(matrix_sdk::ruma::api::error::Error::new(
            StatusCode::FORBIDDEN,
            ErrorBody::Standard(StandardErrorBody::new(
                ErrorKind::Forbidden,
                "forbidden".to_owned(),
            )),
        )),
    ));
    assert!(!is_timestamp_unsupported_http(&forbidden));
}

#[test]
fn date_fallback_scan_handles_out_of_order_timestamps_whole_older_page_and_future_date() {
    use crate::matrix::rooms::DateFallbackScan;

    let ev = |id: &str, ty: &str, ts: u64| {
        serde_json::json!({
            "event_id": id,
            "type": ty,
            "origin_server_ts": ts,
        })
        .to_string()
    };

    // Out-of-order federated timestamps: a skewed older event (1000) before valid >= 1500
    // events on the same page must not abort scanning that page; earliest >= ts_ms wins,
    // ties prefer the later-scanned (earlier in timeline) event, and message-like wins over state.
    let mut scan = DateFallbackScan::new(1500);
    let page1 = [
        ev("$skewed_old:remote", "m.room.message", 1000),
        ev("$newer:local", "m.room.message", 2500),
        ev("$tie_later_in_tl:local", "m.room.message", 2000),
        ev("$tie_earlier_in_tl:local", "m.room.message", 2000),
        ev("$state_earlier:local", "m.room.name", 1900),
    ];
    assert!(!scan.scan_page(page1.iter().map(String::as_str)));

    // A whole page strictly older than ts_ms stops paging cleanly.
    let page2 = [
        ev("$old_a:local", "m.room.message", 1499),
        ev("$old_b:local", "m.room.message", 1200),
    ];
    assert!(scan.scan_page(page2.iter().map(String::as_str)));
    assert_eq!(scan.finish().as_deref(), Some("$tie_earlier_in_tl:local"));

    // Future date: first page has only older events -> stops immediately with None (NotFound).
    let mut future_scan = DateFallbackScan::new(999_999);
    assert!(
        future_scan.scan_page(
            [ev("$latest:local", "m.room.message", 5000)]
                .iter()
                .map(String::as_str)
        )
    );
    assert_eq!(future_scan.finish(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn event_by_timestamp_maps_ok_not_found_and_failures_over_http() {
    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{DateJumpError, MatrixCmd, MatrixEvent};

    const ROOM: &str = "!date:localhost";
    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(|request| {
            if request.method == "GET" && request.path.contains("/messages") {
                return Some(fake::Reply::Json(
                    serde_json::json!({
                        "start": "s0",
                        "end": serde_json::Value::Null,
                        "chunk": [{
                            "event_id": "$fallback:localhost",
                            "type": "m.room.message",
                            "sender": "@alice:localhost",
                            "origin_server_ts": 5000,
                            "content": {}
                        }]
                    })
                    .to_string(),
                ));
            }
            if request.method != "GET" || !request.path.contains("/timestamp_to_event") {
                return None;
            }
            if request.query.contains("ts=1000") {
                return Some(fake::Reply::Json(
                    serde_json::json!({
                        "event_id": "$found:localhost",
                        "origin_server_ts": 1234
                    })
                    .to_string(),
                ));
            }
            if request.query.contains("ts=2000") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_NOT_FOUND", "error": "none" }).to_string(),
                ));
            }
            if request.query.contains("ts=3000") {
                return Some(fake::Reply::Status(404, "{}".to_owned()));
            }
            if request.query.contains("ts=4000") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_UNRECOGNIZED", "error": "unsupported" })
                        .to_string(),
                ));
            }
            if request.query.contains("ts=4050") {
                return Some(fake::Reply::Status(
                    405,
                    "<html>405 Not Allowed</html>".to_owned(),
                ));
            }
            if request.query.contains("ts=4060") {
                return Some(fake::Reply::Status(
                    404,
                    "<html>404 Not Found</html>".to_owned(),
                ));
            }
            if request.query.contains("ts=4070") {
                return Some(fake::Reply::Json("<html>200 Proxy Error</html>".to_owned()));
            }
            Some(fake::Reply::Status(
                403,
                serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "forbidden" }).to_string(),
            ))
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    let cases = [
        (1u64, 1000u64, Ok("$found:localhost".to_owned())),
        (2, 2000, Err(DateJumpError::NotFound)),
        (3, 3000, Ok("$fallback:localhost".to_owned())),
        (4, 4000, Ok("$fallback:localhost".to_owned())),
        (5, 4050, Ok("$fallback:localhost".to_owned())),
        (6, 4060, Ok("$fallback:localhost".to_owned())),
        (7, 4070, Ok("$fallback:localhost".to_owned())),
        (8, 5000, Err(DateJumpError::Failed)),
    ];
    for (req, ts_ms, expected) in cases {
        timelines
            .handle(MatrixCmd::EventByTimestamp {
                request: req,
                room_id: ROOM.to_owned(),
                ts_ms,
            })
            .await;
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request,
                    room_id,
                    result,
                }) = events.recv().await
                    && request == req
                    && room_id == ROOM
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for DateEvent");
        assert_eq!(got, expected, "ts_ms={ts_ms}");
    }
    assert!(server.requests().iter().any(|r| {
        r.method == "GET" && r.path.contains("/timestamp_to_event") && r.query.contains("dir=f")
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn event_by_timestamp_falls_back_to_backward_messages_when_unrecognized() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::matrix::left::LeftRooms;
    use crate::matrix::spaces::fake;
    use crate::matrix::{DateJumpError, MatrixCmd, MatrixEvent};

    const ROOM: &str = "!datefb:localhost";
    let mode = std::sync::Arc::new(AtomicUsize::new(0));
    let mode_srv = mode.clone();
    let make_ev = |id: &str, ty: &str, ts: u64| {
        serde_json::json!({
            "event_id": id,
            "type": ty,
            "sender": "@alice:localhost",
            "origin_server_ts": ts,
            "content": {},
        })
    };

    let server = fake::Server::answering(
        serde_json::json!({ "join": { ROOM: fake::joined(false, vec![]) } }),
        Box::new(move |request| {
            if request.method == "GET" && request.path.contains("/timestamp_to_event") {
                return Some(fake::Reply::Status(
                    404,
                    serde_json::json!({ "errcode": "M_UNRECOGNIZED", "error": "unsupported" })
                        .to_string(),
                ));
            }
            if request.method != "GET" || !request.path.contains("/messages") {
                return None;
            }
            let m = mode_srv.load(Ordering::Relaxed);
            let from_q = request
                .query
                .split('&')
                .find_map(|p| p.strip_prefix("from="))
                .unwrap_or("");
            match m {
                // Mode 0: multi-page plain messages (page 1 -> t2, page 2 -> msg_earliest + old).
                0 => {
                    if from_q.is_empty() {
                        Some(fake::Reply::Json(
                            serde_json::json!({
                                "start": "s0",
                                "end": "p2",
                                "chunk": [make_ev("$msg_new:localhost", "m.room.message", 3000)],
                            })
                            .to_string(),
                        ))
                    } else {
                        Some(fake::Reply::Json(
                            serde_json::json!({
                                "start": "p2",
                                "end": "p3",
                                "chunk": [
                                    make_ev("$msg_early:localhost", "m.room.message", 2000),
                                    make_ev("$state_in_range:localhost", "m.room.name", 1900),
                                    make_ev("$before:localhost", "m.room.message", 1000),
                                ],
                            })
                            .to_string(),
                        ))
                    }
                }
                // Mode 1: encrypted event is recognized as message-like.
                1 => Some(fake::Reply::Json(
                    serde_json::json!({
                        "start": "s0",
                        "end": "p2",
                        "chunk": [
                            make_ev("$enc_target:localhost", "m.room.encrypted", 5000),
                            make_ev("$enc_old:localhost", "m.room.encrypted", 1000),
                        ],
                    })
                    .to_string(),
                )),
                // Mode 2: start-of-room reached (`end: null`) with events >= ts_ms -> earliest.
                2 => Some(fake::Reply::Json(
                    serde_json::json!({
                        "start": "s0",
                        "end": serde_json::Value::Null,
                        "chunk": [
                            make_ev("$latest:localhost", "m.room.message", 8000),
                            make_ev("$first_msg:localhost", "m.room.message", 6000),
                            make_ev("$create:localhost", "m.room.create", 5500),
                        ],
                    })
                    .to_string(),
                )),
                // Mode 3: exceeds MAX_DATE_FALLBACK_PAGES without crossing ts_ms -> Unsupported.
                3 => {
                    let next = from_q.parse::<usize>().unwrap_or(0) + 1;
                    Some(fake::Reply::Json(
                        serde_json::json!({
                            "start": from_q,
                            "end": next.to_string(),
                            "chunk": [make_ev(&format!("$p{next}:localhost"), "m.room.message", 9000)],
                        })
                        .to_string(),
                    ))
                }
                // Mode 4: /messages HTTP 4xx error -> Failed (avoids 5xx backoff retries).
                _ => Some(fake::Reply::Status(
                    403,
                    serde_json::json!({ "errcode": "M_FORBIDDEN", "error": "forbidden" })
                        .to_string(),
                )),
            }
        }),
    )
    .await;
    let client = fake_client_with_cache(&server.url).await;
    let (mut timelines, mut events, _watches) =
        live_timelines_of(client.clone(), &LeftRooms::default());

    async fn run_case(
        timelines: &mut crate::matrix::rooms::Timelines,
        events: &mut crate::matrix::MatrixEventRx,
        req: u64,
        ts_ms: u64,
    ) -> std::result::Result<String, DateJumpError> {
        timelines
            .handle(MatrixCmd::EventByTimestamp {
                request: req,
                room_id: ROOM.to_owned(),
                ts_ms,
            })
            .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(MatrixEvent::DateEvent {
                    request,
                    room_id,
                    result,
                }) = events.recv().await
                    && request == req
                    && room_id == ROOM
                {
                    break result;
                }
            }
        })
        .await
        .expect("timed out waiting for DateEvent")
    }

    // 1. Multi-page backward search finds earliest message-like event >= 1500 (prefers
    //    m.room.message over state event m.room.name at 1900).
    mode.store(0, Ordering::Relaxed);
    assert_eq!(
        run_case(&mut timelines, &mut events, 1, 1500).await,
        Ok("$msg_early:localhost".to_owned())
    );

    // 2. Future timestamp returns NotFound immediately on page 1.
    assert_eq!(
        run_case(&mut timelines, &mut events, 2, 999_999).await,
        Err(DateJumpError::NotFound)
    );

    // 3. Encrypted m.room.encrypted event matches.
    mode.store(1, Ordering::Relaxed);
    assert_eq!(
        run_case(&mut timelines, &mut events, 3, 4000).await,
        Ok("$enc_target:localhost".to_owned())
    );

    // 4. Start-of-room (`end: null`) returns earliest message-like event.
    mode.store(2, Ordering::Relaxed);
    assert_eq!(
        run_case(&mut timelines, &mut events, 4, 5000).await,
        Ok("$first_msg:localhost".to_owned())
    );

    // 5. Exceeding page cap returns Unsupported.
    mode.store(3, Ordering::Relaxed);
    assert_eq!(
        run_case(&mut timelines, &mut events, 5, 1000).await,
        Err(DateJumpError::Unsupported)
    );

    // 6. /messages server failure returns Failed.
    mode.store(4, Ordering::Relaxed);
    assert_eq!(
        run_case(&mut timelines, &mut events, 6, 1000).await,
        Err(DateJumpError::Failed)
    );
}
