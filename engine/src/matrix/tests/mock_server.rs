//! A small homeserver inside the test program, for the tests that run the whole worker: it logs in,
//! answers the sync, and fails, holds or refuses requests as a test asks.

pub(super) struct MockMatrixServer {
    pub(super) base_url: String,
    pub(super) expire_soft: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) expire_hard: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync is answered with what the client cannot read.
    pub(super) bad_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync gets no answer, ever: a hung server.
    pub(super) stall_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests so far.
    pub(super) syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Sync requests are held, never answered, as a long poll that does not end:
    /// one goes only when the client closes it, which it does when its sync stops.
    pub(super) hold_sync: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sync requests held now ([`Self::hold_sync`]).
    pub(super) held_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Messages sent so far (`PUT …/send/m.room.message/…`), each try.
    pub(super) messages: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Every message sent is answered 503: a passing failure.
    pub(super) fail_sends: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Every sync asked from a position is answered 500: a server that fails on the
    /// session's position.
    pub(super) fail_pos: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Syncs asked from no position (a fresh start of a sync session) once the server
    /// has failed on a position.
    pub(super) fresh_syncs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Logins get a refresh token too, and every refresh is answered as one with a
    /// token used before: 403 `M_FORBIDDEN`.
    pub(super) refuse_refresh: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Before [`Self::refuse_refresh`] does so, one refresh is answered with new
    /// tokens, which run out like the first ones.
    pub(super) refresh_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The next message sent is held until [`Self::let_send_go`] says so, then answered
    /// as one with an access token that ran out.
    pub(super) expire_send: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) let_send_go: std::sync::Arc<tokio::sync::Notify>,
    pub(super) task: tokio::task::JoinHandle<()>,
}

impl Drop for MockMatrixServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockMatrixServer {
    pub(super) async fn start(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, false).await
    }

    pub(super) async fn start_with_room(different_reauth_device: bool) -> Self {
        Self::start_inner(different_reauth_device, true).await
    }

    async fn start_inner(different_reauth_device: bool, include_room: bool) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let expire_soft = Arc::new(AtomicBool::new(false));
        let expire_hard = Arc::new(AtomicBool::new(false));
        let bad_sync = Arc::new(AtomicBool::new(false));
        let stall_sync = Arc::new(AtomicBool::new(false));
        let syncs = Arc::new(AtomicUsize::new(0));
        let hold_sync = Arc::new(AtomicBool::new(false));
        let held_syncs = Arc::new(AtomicUsize::new(0));
        let messages = Arc::new(AtomicUsize::new(0));
        let logins = Arc::new(AtomicUsize::new(0));
        let fail_sends = Arc::new(AtomicBool::new(false));
        let fail_pos = Arc::new(AtomicBool::new(false));
        let fresh_syncs = Arc::new(AtomicUsize::new(0));
        let pos_failures = Arc::new(AtomicUsize::new(0));
        let refuse_refresh = Arc::new(AtomicBool::new(false));
        let refresh_once = Arc::new(AtomicBool::new(false));
        let expire_send = Arc::new(AtomicBool::new(false));
        let let_send_go = Arc::new(tokio::sync::Notify::new());

        let es = expire_soft.clone();
        let eh = expire_hard.clone();
        let bad = bad_sync.clone();
        let stall = stall_sync.clone();
        let counted = syncs.clone();
        let hold = hold_sync.clone();
        let held = held_syncs.clone();
        let sent = messages.clone();
        let failing = fail_sends.clone();
        let failing_pos = fail_pos.clone();
        let fresh = fresh_syncs.clone();
        let pos_failed = pos_failures.clone();
        let used_refresh = refuse_refresh.clone();
        let good_refresh = refresh_once.clone();
        let expiring_send = expire_send.clone();
        let send_goes = let_send_go.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let es = es.clone();
                let eh = eh.clone();
                let bad = bad.clone();
                let stall = stall.clone();
                let counted = counted.clone();
                let hold = hold.clone();
                let held = held.clone();
                let sent = sent.clone();
                let logins = logins.clone();
                let failing = failing.clone();
                let sent = sent.clone();
                let failing_pos = failing_pos.clone();
                let fresh = fresh.clone();
                let pos_failed = pos_failed.clone();
                let used_refresh = used_refresh.clone();
                let good_refresh = good_refresh.clone();
                let expiring_send = expiring_send.clone();
                let send_goes = send_goes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = req.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let raw_path = parts.next().unwrap_or("/");
                    let path = raw_path.split('?').next().unwrap_or("/");
                    let auth_tok = lines.clone().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization").then(|| {
                            v.trim()
                                .strip_prefix("Bearer ")
                                .unwrap_or(v.trim())
                                .to_owned()
                        })
                    });

                    if path.contains("sync") && stall.load(Ordering::SeqCst) {
                        counted.fetch_add(1, Ordering::SeqCst);
                        // Held open, never answered.
                        let _stream = stream;
                        return std::future::pending::<()>().await;
                    }
                    let (status, body) = if path == "/_matrix/client/versions" {
                        (
                            "200 OK",
                            r#"{"versions":["v1.11"],"unstable_features":{"org.matrix.simplified_msc3575":true}}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "GET" {
                        (
                            "200 OK",
                            r#"{"flows":[{"type":"m.login.password"}]}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/login" && method == "POST" {
                        let count = logins.fetch_add(1, Ordering::SeqCst) + 1;
                        let dev = if count > 1 && different_reauth_device {
                            "OTHERDEV"
                        } else {
                            "SOFTDEV1"
                        };
                        let refresh = if used_refresh.load(Ordering::SeqCst) {
                            format!(r#","refresh_token":"ref_{count}","expires_in_ms":60000"#)
                        } else {
                            String::new()
                        };
                        (
                            "200 OK",
                            format!(
                                r#"{{"user_id":"@alice:localhost","device_id":"{dev}","access_token":"tok_{count}"{refresh}}}"#
                            ),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && good_refresh.swap(false, Ordering::SeqCst)
                    {
                        (
                            "200 OK",
                            r#"{"access_token":"tok_1_again","refresh_token":"ref_1_again","expires_in_ms":60000}"#.to_owned(),
                        )
                    } else if path == "/_matrix/client/v3/refresh"
                        && used_refresh.load(Ordering::SeqCst)
                    {
                        (
                            "403 Forbidden",
                            r#"{"errcode":"M_FORBIDDEN","error":"refresh token isn't valid anymore"}"#.to_owned(),
                        )
                    } else if path.contains("sync") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        if hold.load(Ordering::SeqCst) {
                            // Read on (the rest of the request may come apart) until
                            // the client closes the connection or it breaks.
                            held.fetch_add(1, Ordering::SeqCst);
                            let mut rest = [0u8; 1024];
                            while matches!(stream.read(&mut rest).await, Ok(n) if n > 0) {}
                            held.fetch_sub(1, Ordering::SeqCst);
                            return;
                        }
                        let from_pos = raw_path.contains("pos=");
                        if !from_pos && pos_failed.load(Ordering::SeqCst) > 0 {
                            fresh.fetch_add(1, Ordering::SeqCst);
                        }
                        let is_tok1 = matches!(auth_tok.as_deref(), Some("tok_1" | "tok_1_again"));
                        if from_pos && failing_pos.load(Ordering::SeqCst) {
                            pos_failed.fetch_add(1, Ordering::SeqCst);
                            (
                                "500 Internal Server Error",
                                r#"{"errcode":"M_UNKNOWN","error":"internal"}"#.to_owned(),
                            )
                        } else if bad.load(Ordering::SeqCst) {
                            // A `pos` that is not a string: the client cannot take it in.
                            ("200 OK", r#"{"pos":5,"lists":{},"rooms":{}}"#.to_owned())
                        } else if is_tok1 && eh.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"hard expired","soft_logout":false}"#.to_owned(),
                            )
                        } else if is_tok1 && es.load(Ordering::SeqCst) {
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"soft expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if include_room {
                            (
                                "200 OK",
                                r#"{"pos":"1","lists":{"all_rooms":{"count":1}},"rooms":{"!room:localhost":{"name":"Test Room","initial":true,"required_state":[{"type":"m.room.create","state_key":"","sender":"@alice:localhost","event_id":"$c1","origin_server_ts":1,"content":{"creator":"@alice:localhost"}},{"type":"m.room.member","state_key":"@alice:localhost","sender":"@alice:localhost","event_id":"$m1","origin_server_ts":2,"content":{"membership":"join"}}],"timeline":[]}}}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", r#"{"pos":"1","lists":{},"rooms":{}}"#.to_owned())
                        }
                    } else if method == "PUT" && path.contains("/send/m.room.message/") {
                        let n = sent.fetch_add(1, Ordering::SeqCst);
                        if expiring_send.swap(false, Ordering::SeqCst) {
                            send_goes.notified().await;
                            (
                                "401 Unauthorized",
                                r#"{"errcode":"M_UNKNOWN_TOKEN","error":"expired","soft_logout":true}"#.to_owned(),
                            )
                        } else if failing.load(Ordering::SeqCst) {
                            (
                                "503 Service Unavailable",
                                r#"{"errcode":"M_UNKNOWN","error":"unavailable"}"#.to_owned(),
                            )
                        } else {
                            ("200 OK", format!(r#"{{"event_id":"$sent{n}:localhost"}}"#))
                        }
                    } else if method == "GET" && path.contains("/state/m.room.encryption") {
                        // No room here is encrypted: sending asks before it sends.
                        (
                            "404 Not Found",
                            r#"{"errcode":"M_NOT_FOUND","error":"not found"}"#.to_owned(),
                        )
                    } else if path.starts_with("/_matrix/client/") {
                        ("200 OK", "{}".to_owned())
                    } else {
                        ("404 Not Found", "{}".to_owned())
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        Self {
            base_url,
            expire_soft,
            expire_hard,
            bad_sync,
            stall_sync,
            syncs,
            hold_sync,
            held_syncs,
            messages,
            fail_sends,
            fail_pos,
            fresh_syncs,
            refuse_refresh,
            refresh_once,
            expire_send,
            let_send_go,
            task,
        }
    }
}
