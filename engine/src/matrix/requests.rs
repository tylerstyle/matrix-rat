//! What one request to the homeserver may cost in retries and in time.
//!
//! The SDK's own default, for every request that sets no policy of its own, retries a
//! 5xx answer or a 429 ("slow down") for up to fifteen minutes, and before each try waits
//! as long as a 429 asks, however long that is. So a homeserver that restarts, or one
//! that asks for ten minutes' patience, held a request the user waits for (renaming a
//! device, ignoring someone) for as long, and with it every request queued behind it.
//!
//! Here the client's default retries once, after a pause of at most five seconds; a
//! 429's wait is honoured, once. That alone still lets a 429 ask for minutes, so the
//! steps of a queue that works through its requests one by one, and the requests the
//! user waits on, also get a time budget ([`STEP`]).
//!
//! The sync and the send queue keep their own policies (they set them on each request);
//! the browser's SDK does not retry at all, and its requests get the same budgets.

use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use matrix_sdk::config::RequestConfig;

/// The default of every request the app's native clients send that sets none of its own.
#[cfg(not(target_family = "wasm"))]
pub(super) fn config() -> RequestConfig {
    // `retry_limit` counts the first try: one retry. It also lets a request that could
    // not reach the server try once more (without a limit the SDK never retries those).
    RequestConfig::new()
        .retry_limit(2)
        .max_retry_time(Duration::from_secs(5))
}

/// For the client of a login by a QR code, which exists for that login only: the same,
/// with more patience. While the two devices wait for each other each asks the server once
/// a second, and Continuwuity by default lets one address make thirty requests a minute
/// without a login, then frees one every two seconds. One retry after half a second is too
/// early for that, and the refused request ends the login; the growing pauses of up to
/// five retries are longer than what the next free one takes. That is for the way of
/// MSC4388. In the older one (MSC4108) the SDK asks without any retry, whatever is set
/// here, and "too many requests" ends the login, which says so.
#[cfg(not(target_family = "wasm"))]
pub(super) fn patient() -> RequestConfig {
    config().retry_limit(6)
}

/// How long a request the user waits on, or one step of a queue of them, may take in
/// all: tries, pauses and a 429's wait together.
pub(super) const STEP: Duration = Duration::from_secs(30);

/// For a request that the user waits on and that may rightly take the server longer than a
/// [`STEP`]: more than both tries of the native client, with the pause between them. The
/// browser's SDK bounds no request, so without a limit the wait would never end.
pub(super) const BOTH_TRIES: Duration = Duration::from_secs(90);

/// The same for work that is up to some twenty requests in a row, none of which has a limit of its
/// own: a server that is slow with each of them still gets there.
pub(super) const MANY_REQUESTS: Duration = Duration::from_secs(600);

/// What a step that ran out of [`STEP`] (or its own budget) tells the user.
pub(super) const TOO_SLOW: &str = "the server did not answer in time";

/// For the user, when the time to `what` ran out. The log gets a line too.
pub(super) fn late(what: &'static str) -> String {
    tracing::warn!(why = %crate::logsafe::TIMED_OUT, "could not {what}");
    format!("Could not {what}: {TOO_SLOW}")
}

/// For the user, when the time for a change ran out: the server may have `done` it all the
/// same ("the room was renamed"). The log gets a line too.
pub(super) fn unsure(done: &'static str) -> String {
    tracing::warn!(why = %crate::logsafe::TIMED_OUT, "it is not known whether {done}");
    format!("It is not known whether {done}: {TOO_SLOW}")
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::time::Duration;

    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::matrix::MatrixSession;
    use matrix_sdk::ruma::events::ignored_user_list::IgnoredUserListEventContent;

    use crate::matrix::spaces::fake;
    use crate::paths::Paths;

    /// A request that sets no policy of its own, sent by the app's client, gives up
    /// on a server that keeps answering 503 after one retry, within seconds. The SDK's
    /// default tried again and again for fifteen minutes.
    #[tokio::test]
    async fn a_request_to_a_failing_server_is_tried_twice_and_then_given_up() {
        let server = fake::Server::answering(
            serde_json::json!({}),
            Box::new(|request| {
                (request.method == "PUT" && request.path.contains("/account_data/")).then(|| {
                    fake::Reply::Status(
                        503,
                        r#"{"errcode":"M_UNKNOWN","error":"restarting"}"#.to_owned(),
                    )
                })
            }),
        )
        .await;
        let root = std::env::temp_dir().join(format!(
            "matrix-rat-requests-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "requests".into(),
        };
        paths.create_dirs().unwrap();
        let client = crate::matrix::session::offline_client(&paths, &server.url, "secret", false)
            .await
            .unwrap();
        client
            .restore_session(matrix_sdk::AuthSession::Matrix(MatrixSession {
                meta: matrix_sdk::SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "FAKE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            }))
            .await
            .unwrap();

        let started = std::time::Instant::now();
        let sent = tokio::time::timeout(
            Duration::from_secs(20),
            client
                .account()
                .set_account_data(IgnoredUserListEventContent::default()),
        )
        .await
        .expect("the request gives up within seconds");
        assert!(sent.is_err(), "the server never took it");
        assert!(started.elapsed() < Duration::from_secs(10));
        let tries = server
            .requests()
            .iter()
            .filter(|request| request.method == "PUT")
            .count();
        assert_eq!(tries, 2, "one try and one retry");
        drop(client);
        let _ = std::fs::remove_dir_all(&root);
    }
}
