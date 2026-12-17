//! A fault proxy between the app and the test homeserver: it passes requests on
//! and breaks some of them on purpose, the way a network and a homeserver in trouble do,
//! so that what the app says and does then can be checked against a real server.
//!
//! One request per connection (`Connection: close` both ways). Rules pick requests by
//! method, a part of the path and a part of the body, from the `after`-th on and for
//! `times` of them; the first rule with a fault for a request decides. `down_for` is a restart of the
//! homeserver: connections that wait are reset, new ones are refused until it is over.
//!
//! The tests are ignored (they need `scripts/dev-homeserver.sh`); run them with
//! `cargo test chaos -- --ignored --test-threads=1`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// What happens to a request a rule picked.
#[derive(Clone, Copy, Debug)]
pub(super) enum Fault {
    /// Answered here with `code` and a Matrix error body (`Retry-After` and
    /// `retry_after_ms` for `retry_after`); never passed on.
    Status {
        code: u16,
        errcode: &'static str,
        retry_after: Option<Duration>,
    },
    /// The connection is reset before anything is passed on.
    Reset,
    /// Passed on; the answer's head comes (if `after_head`), then nothing, the
    /// connection held open.
    Stall { after_head: bool },
    /// Passed on; the answer is cut after `at` bytes of its body.
    Truncate { at: usize },
    /// Passed on; the answer's body comes at `bytes_per_s`.
    Drip { bytes_per_s: usize },
    /// Not passed on: 200 with a body that is no JSON.
    Corrupt,
    /// Not passed on: 401 `M_UNKNOWN_TOKEN` with `soft_logout: true`.
    SoftLogout,
}

/// Which requests a fault is for.
pub(super) struct Rule {
    method: Option<&'static str>,
    path: &'static str,
    body: Option<&'static str>,
    after: usize,
    times: Option<usize>,
    fault: Fault,
    seen: usize,
}

impl Rule {
    /// Every request whose path has `path` in it.
    pub(super) fn on(path: &'static str, fault: Fault) -> Self {
        Self {
            method: None,
            path,
            body: None,
            after: 0,
            times: None,
            fault,
            seen: 0,
        }
    }

    pub(super) fn method(mut self, method: &'static str) -> Self {
        self.method = Some(method);
        self
    }

    /// Only requests with `part` in their body (the room list's sync and the encryption
    /// sync go to the same path; their bodies name their connection).
    pub(super) fn body(mut self, part: &'static str) -> Self {
        self.body = Some(part);
        self
    }

    /// The first `n` that match pass untouched.
    pub(super) fn after(mut self, n: usize) -> Self {
        self.after = n;
        self
    }

    /// Only `n` of them get the fault.
    pub(super) fn times(mut self, n: usize) -> Self {
        self.times = Some(n);
        self
    }

    fn picks(&mut self, request: &Request) -> Option<Fault> {
        let matches = self.method.is_none_or(|method| method == request.method)
            && request.path.contains(self.path)
            && self
                .body
                .is_none_or(|part| String::from_utf8_lossy(&request.body).contains(part));
        if !matches {
            return None;
        }
        self.seen += 1;
        let nth = self.seen - 1;
        let within = self.times.is_none_or(|times| nth < self.after + times);
        (nth >= self.after && within).then_some(self.fault)
    }
}

/// A request as it came: its head is passed on as it is, but for `Connection`.
#[derive(Clone)]
pub(super) struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    head: Vec<String>,
    pub body: Vec<u8>,
}

#[derive(Default)]
struct State {
    rules: Vec<Rule>,
    seen: Vec<Request>,
    /// When each request refused while the homeserver was "down" came, and its path
    /// (empty: none came). Never in `seen`: they got no further.
    refused: Vec<(tokio::time::Instant, String)>,
    /// The longest a sync request may wait for news (`short_polls`).
    poll_cap: Option<Duration>,
}

pub(super) struct Proxy {
    pub url: String,
    state: Arc<Mutex<State>>,
    /// Until when the homeserver is "down", bumped by each `down_for`.
    down: watch::Sender<Option<tokio::time::Instant>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    /// A proxy in front of `upstream` (`http://host:port`).
    pub(super) async fn start(upstream: &str) -> Self {
        let upstream = upstream
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let (down, _) = watch::channel(None);
        let shared = state.clone();
        let downs = down.clone();
        let task = tokio::spawn(async move {
            // Ended with the proxy (its task aborted), and with them what they hold.
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((client, _)) = listener.accept().await {
                while connections.try_join_next().is_some() {}
                let state = shared.clone();
                let downs = downs.subscribe();
                let upstream = upstream.clone();
                connections.spawn(async move { serve(client, upstream, state, downs).await });
            }
        });
        Self {
            url,
            state,
            down,
            task,
        }
    }

    pub(super) fn add(&self, rule: Rule) {
        self.state.lock().unwrap().rules.push(rule);
    }

    /// Sync requests wait at most `cap` for news at the server, so that a healthy sync
    /// answers more often than a short watchdog of a test looks.
    pub(super) fn short_polls(&self, cap: Duration) {
        self.state.lock().unwrap().poll_cap = Some(cap);
    }

    pub(super) fn clear(&self) {
        self.state.lock().unwrap().rules.clear();
    }

    /// A restart of the homeserver: what waits is reset, and new connections are refused
    /// for `time`.
    pub(super) fn down_for(&self, time: Duration) {
        self.down
            .send_replace(Some(tokio::time::Instant::now() + time));
    }

    /// The connections refused so far while the homeserver was down.
    pub(super) fn refused(&self) -> usize {
        self.state.lock().unwrap().refused.len()
    }

    /// When those of them whose path has `path` in it came, in order.
    pub(super) fn refused_on(&self, path: &str) -> Vec<tokio::time::Instant> {
        let state = self.state.lock().unwrap();
        let mut at: Vec<_> = state
            .refused
            .iter()
            .filter(|(_, seen)| seen.contains(path))
            .map(|(at, _)| *at)
            .collect();
        at.sort();
        at
    }

    /// The requests so far whose path has `path` in it.
    pub(super) fn seen(&self, path: &str) -> Vec<Request> {
        let state = self.state.lock().unwrap();
        state
            .seen
            .iter()
            .filter(|request| request.path.contains(path))
            .cloned()
            .collect()
    }
}

fn is_down(downs: &watch::Receiver<Option<tokio::time::Instant>>) -> bool {
    downs
        .borrow()
        .is_some_and(|until| tokio::time::Instant::now() < until)
}

/// Resets the connection: no answer, an RST.
fn reset(stream: TcpStream) {
    let _ = stream.set_zero_linger();
    drop(stream);
}

async fn serve(
    mut client: TcpStream,
    upstream: String,
    state: Arc<Mutex<State>>,
    mut downs: watch::Receiver<Option<tokio::time::Instant>>,
) {
    if is_down(&downs) {
        // What it was, to be counted; then the reset all the same.
        let came = tokio::time::Instant::now();
        let request = tokio::time::timeout(Duration::from_secs(1), read_request(&mut client))
            .await
            .ok()
            .flatten();
        let path = request.map(|request| request.path).unwrap_or_default();
        state.lock().unwrap().refused.push((came, path));
        reset(client);
        return;
    }
    let Some(request) = read_request(&mut client).await else {
        return;
    };
    let (fault, poll_cap) = {
        let mut state = state.lock().unwrap();
        state.seen.push(request.clone());
        // Each rule counts every request it matches, also those an earlier rule took.
        let picked: Vec<Option<Fault>> = state
            .rules
            .iter_mut()
            .map(|rule| rule.picks(&request))
            .collect();
        let fault = picked.into_iter().flatten().next();
        (fault, state.poll_cap)
    };
    let request = match poll_cap {
        Some(cap) if request.path.contains("/sync") => capped(request, cap),
        _ => request,
    };
    let work = answer(&mut client, &upstream, &request, fault);
    // Also when the proxy is gone (its sender dropped): nothing is held after it.
    let went_down = async {
        while downs.changed().await.is_ok() {
            if is_down(&downs) {
                return;
            }
        }
    };
    let reset_it = tokio::select! {
        () = work => matches!(fault, Some(Fault::Reset)),
        () = went_down => true,
    };
    if reset_it {
        reset(client);
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..n]);
    };
    let head_text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head_text.split("\r\n");
    let first = lines.next()?.to_owned();
    let mut parts = first.split(' ');
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (target, String::new()),
    };
    let mut head: Vec<String> = std::iter::once(first)
        .chain(lines.map(ToOwned::to_owned))
        .collect();
    let header = |line: &String, wanted: &str| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(wanted))
    };
    if head.iter().any(|line| {
        header(line, "transfer-encoding") && line.to_ascii_lowercase().contains("chunked")
    }) {
        // Passed on whole, with its length.
        let body = dechunk(stream, bytes[end + 4..].to_vec()).await?;
        head.retain(|line| !header(line, "transfer-encoding") && !header(line, "content-length"));
        head.push(format!("Content-Length: {}", body.len()));
        return Some(Request {
            method,
            path,
            query,
            head,
            body,
        });
    }
    let length: usize = head
        .iter()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = bytes[end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Request {
        method,
        path,
        query,
        head,
        body,
    })
}

/// A body sent in chunks (`Transfer-Encoding: chunked`; `buffered`: what of it was read
/// with the head), whole. Trailers are not expected.
async fn dechunk(stream: &mut TcpStream, buffered: Vec<u8>) -> Option<Vec<u8>> {
    let mut data = buffered;
    let mut chunk = [0u8; 8192];
    let mut body = Vec::new();
    let mut at = 0;
    loop {
        let line_end = loop {
            if let Some(n) = data[at..].windows(2).position(|w| w == b"\r\n") {
                break at + n;
            }
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..n]);
        };
        let size_line = String::from_utf8_lossy(&data[at..line_end]).into_owned();
        let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
        at = line_end + 2;
        // The piece and the line end after it (after the last, empty one: the body's end).
        // A size beyond any memory ends the request, as one cut off does.
        let end = at.checked_add(size)?.checked_add(2)?;
        while data.len() < end {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..n]);
        }
        if size == 0 {
            return Some(body);
        }
        body.extend_from_slice(&data[at..end - 2]);
        at = end;
    }
}

/// The request with its `timeout` (the wait for news, in milliseconds) at most `cap`.
fn capped(mut request: Request, cap: Duration) -> Request {
    if !request.query.contains("timeout=") {
        return request;
    }
    let cap = cap.as_millis() as u64;
    let query: Vec<String> = request
        .query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some(("timeout", wait)) if wait.parse::<u64>().is_ok_and(|wait| wait > cap) => {
                format!("timeout={cap}")
            }
            _ => pair.to_owned(),
        })
        .collect();
    request.query = query.join("&");
    let version = request.head[0]
        .rsplit(' ')
        .next()
        .unwrap_or("HTTP/1.1")
        .to_owned();
    request.head[0] = format!(
        "{} {}?{} {version}",
        request.method, request.path, request.query
    );
    request
}

/// The request as it goes on: `Connection: close`, and the upstream's `Host`.
fn passed_on(request: &Request, upstream: &str) -> Vec<u8> {
    let mut out = String::new();
    for (n, line) in request.head.iter().enumerate() {
        let name = line.split(':').next().unwrap_or_default();
        if n > 0 && (name.eq_ignore_ascii_case("connection") || name.eq_ignore_ascii_case("host")) {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(&format!("Host: {upstream}\r\nConnection: close\r\n\r\n"));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&request.body);
    bytes
}

/// The upstream's whole answer (it closes after it), its head with `Connection: close`.
async fn fetch(upstream: &str, request: &Request) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut server = TcpStream::connect(upstream).await.ok()?;
    server.write_all(&passed_on(request, upstream)).await.ok()?;
    let mut answer = Vec::new();
    server.read_to_end(&mut answer).await.ok()?;
    let end = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head_text = String::from_utf8_lossy(&answer[..end]).into_owned();
    let mut head = String::new();
    for line in head_text.split("\r\n") {
        let name = line.split(':').next().unwrap_or_default();
        if name.eq_ignore_ascii_case("connection") {
            continue;
        }
        head.push_str(line);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    Some((head.into_bytes(), answer[end + 4..].to_vec()))
}

/// Holds a stalled answer until the client gives up on it (closes the connection): its
/// task and socket are not kept after that.
async fn until_closed(client: &mut TcpStream) {
    let mut buf = [0u8; 512];
    while matches!(client.read(&mut buf).await, Ok(n) if n > 0) {}
}

async fn answer(client: &mut TcpStream, upstream: &str, request: &Request, fault: Option<Fault>) {
    match fault {
        Some(Fault::Reset) => {}
        Some(Fault::Status {
            code,
            errcode,
            retry_after,
        }) => {
            let mut body = serde_json::json!({ "errcode": errcode, "error": "chaos" });
            let mut extra = String::new();
            if let Some(after) = retry_after {
                body["retry_after_ms"] = serde_json::json!(after.as_millis() as u64);
                // Whole seconds, rounded up: a part of one is no "0".
                extra = format!("Retry-After: {}\r\n", after.as_millis().div_ceil(1000));
            }
            let body = body.to_string();
            let head = format!(
                "HTTP/1.1 {code} Chaos\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                body.len()
            );
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body.as_bytes()).await;
        }
        Some(Fault::SoftLogout) => {
            let body = serde_json::json!({
                "errcode": "M_UNKNOWN_TOKEN",
                "error": "chaos",
                "soft_logout": true,
            })
            .to_string();
            let head = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body.as_bytes()).await;
        }
        Some(Fault::Corrupt) => {
            let body = "{\"pos\": this is no json";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body.as_bytes()).await;
        }
        Some(Fault::Stall { after_head: false }) => until_closed(client).await,
        other => {
            let Some((head, body)) = fetch(upstream, request).await else {
                return;
            };
            match other {
                Some(Fault::Stall { .. }) => {
                    let _ = client.write_all(&head).await;
                    until_closed(client).await;
                }
                Some(Fault::Truncate { at }) => {
                    let _ = client.write_all(&head).await;
                    let _ = client.write_all(&body[..at.min(body.len())]).await;
                }
                Some(Fault::Drip { bytes_per_s }) => {
                    let _ = client.write_all(&head).await;
                    // Ten pieces a second.
                    let piece = (bytes_per_s / 10).max(1);
                    for part in body.chunks(piece) {
                        if client.write_all(part).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                _ => {
                    let _ = client.write_all(&head).await;
                    let _ = client.write_all(&body).await;
                }
            }
        }
    }
    let _ = client.flush().await;
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use matrix_sdk::Client;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use super::{Fault, Proxy, Rule};
    use crate::format::Outgoing;
    use crate::matrix::{
        MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle, SecretStoreMode, SyncStatus,
        WorkerOptions, spawn_with,
    };
    use crate::model::SendState;
    use crate::paths::Paths;

    const SYNC: &str = "/sync";

    /// Waits up to two seconds for `done`.
    async fn soon(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..100 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{what}");
    }

    /// A stalled answer is not held after its client gave up, and nothing of the proxy is
    /// held after it is gone: each such connection's task, its socket and the proxy's
    /// state were kept until the test's runtime ended.
    #[tokio::test]
    async fn a_stalled_connection_ends_with_its_client_and_all_end_with_the_proxy() {
        use tokio::io::AsyncWriteExt;

        // A stall before the head never asks the upstream.
        let proxy = Proxy::start("127.0.0.1:9").await;
        proxy.add(Rule::on("/stall", Fault::Stall { after_head: false }));
        let address = proxy.url.trim_start_matches("http://").to_owned();
        let ask = || async {
            let mut client = tokio::net::TcpStream::connect(&address).await.unwrap();
            client
                .write_all(b"GET /stall HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            client
        };
        let state = std::sync::Arc::downgrade(&proxy.state);
        let held = || state.strong_count();
        let idle = held();
        let client = ask().await;
        soon("the connection served", || held() == idle + 1).await;
        drop(client);
        soon("the stalled answer let go when its client left", || {
            held() == idle
        })
        .await;
        let _client = ask().await;
        soon("the connection served", || held() == idle + 1).await;
        drop(proxy);
        soon("nothing held after the proxy", || held() == 0).await;
    }

    /// A piece of a chunked body that says it is larger than any memory ends the
    /// request; before, adding up where it ends overflowed.
    #[tokio::test]
    async fn a_chunked_body_with_a_size_beyond_memory_is_no_request() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let sender = tokio::spawn(async move {
            let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
            client
                .write_all(
                    b"POST /sync HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n\
                      ffffffffffffffff\r\nhello\r\n",
                )
                .await
                .unwrap();
            client
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = super::read_request(&mut stream).await;
        let _client = sender.await.unwrap();
        assert!(request.is_none());
    }

    /// A request whose body comes in chunks is passed on whole, with its length: it was
    /// passed on with no length, and its body cut to what came with its head.
    #[tokio::test]
    async fn a_request_with_a_chunked_body_is_read_whole() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let sender = tokio::spawn(async move {
            let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
            client
                .write_all(
                    b"POST /sync HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            client
                .write_all(b"6;x=y\r\n world\r\n0\r\n\r\n")
                .await
                .unwrap();
            client
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = super::read_request(&mut stream).await.expect("a request");
        let _client = sender.await.unwrap();
        assert_eq!(request.body, b"hello world");
        assert!(request.head.iter().any(|line| line == "Content-Length: 11"));
        assert!(
            !request
                .head
                .iter()
                .any(|line| line.to_ascii_lowercase().starts_with("transfer-encoding"))
        );
    }

    fn homeserver() -> String {
        std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
    }

    fn account() -> (String, String) {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
        (var("MATRIX_RAT_TEST_USER"), var("MATRIX_RAT_TEST_PASSWORD"))
    }

    struct Session {
        root: PathBuf,
        paths: Paths,
        handle: MatrixHandle,
        events: MatrixEventRx,
    }

    impl Session {
        /// Logs the worker's device out (the test account keeps no device of each run),
        /// then ends the worker and waits until it has (its store closed), so that its
        /// folder is not removed under it. (A test that panics leaves that to `drop`.)
        async fn end(mut self) {
            self.handle.send(MatrixCmd::Logout);
            let _ = tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(event) = self.events.recv().await {
                    if matches!(event, MatrixEvent::LoggedOut) {
                        return;
                    }
                }
            })
            .await;
            self.handle.send(MatrixCmd::Shutdown);
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                while self.events.recv().await.is_some() {}
            })
            .await;
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.handle.send(MatrixCmd::Shutdown);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The worker, logged in through `proxy`, once its sync is through.
    async fn log_in(proxy: &Proxy, tag: &str, options: WorkerOptions) -> Session {
        let root =
            std::env::temp_dir().join(format!("matrix-rat-chaos-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "chaos".into(),
        };
        paths.create_dirs().unwrap();
        let (handle, events) = spawn_with(paths.clone(), options);
        let (username, password) = account();
        handle.send(MatrixCmd::LoginPassword {
            homeserver: proxy.url.clone(),
            username,
            password: password.into(),
        });
        let mut session = Session {
            root,
            paths,
            handle,
            events,
        };
        until(&mut session.events, 90, "the first sync", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        session
    }

    fn options(stall: Duration) -> WorkerOptions {
        WorkerOptions {
            sync_stall: stall,
            ..WorkerOptions::agent(SecretStoreMode::File)
        }
    }

    /// Waits up to `secs` for an event `wanted` takes; panics on a login failure.
    async fn until(
        events: &mut MatrixEventRx,
        secs: u64,
        what: &str,
        mut wanted: impl FnMut(&MatrixEvent) -> bool,
    ) -> MatrixEvent {
        // What came meanwhile, for a failure to show (the events' `Debug` is private-free).
        let mut trail = std::collections::VecDeque::new();
        let found = tokio::time::timeout(Duration::from_secs(secs), async {
            loop {
                let event = events.recv().await.expect("the worker stopped");
                if let MatrixEvent::LoginFailed(err) = &event {
                    panic!("{err}");
                }
                if wanted(&event) {
                    return event;
                }
                if trail.len() == 40 {
                    trail.pop_front();
                }
                trail.push_back(format!("{event:?}"));
            }
        })
        .await;
        found.unwrap_or_else(|_| panic!("timed out waiting for {what}; before: {trail:#?}"))
    }

    /// The same account in a client of its own, straight to the homeserver, and the rooms
    /// it made.
    struct Helper {
        client: Client,
        rooms: std::sync::Mutex<Vec<matrix_sdk::ruma::OwnedRoomId>>,
    }

    impl Helper {
        /// Leaves and forgets the rooms it made and logs its device out: what the test made
        /// on the server goes with it, so that the tests after it (all of them on the same
        /// account) do not find its rooms. (A test that panics leaves them; the clean-up
        /// script of the test server takes them.)
        async fn end(self) {
            let rooms = std::mem::take(&mut *self.rooms.lock().unwrap());
            for room_id in rooms {
                if let Some(room) = self.client.get_room(&room_id) {
                    let _ = room.leave().await;
                    let _ = room.forget().await;
                }
            }
            let _ = self.client.matrix_auth().logout().await;
        }
    }

    /// The same account in a client of its own, straight to the homeserver.
    async fn helper() -> Helper {
        let client = Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await
            .unwrap();
        let (username, password) = account();
        client
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("matrix-rat chaos test")
            .send()
            .await
            .unwrap();
        Helper {
            client,
            rooms: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// A new room of the helper's (and so of the worker's account), with `messages` in it.
    async fn room_with(helper: &Helper, messages: usize) -> matrix_sdk::Room {
        let room = helper
            .client
            .create_room(matrix_sdk::ruma::api::client::room::create_room::v3::Request::new())
            .await
            .unwrap();
        helper.rooms.lock().unwrap().push(room.room_id().to_owned());
        for n in 0..messages {
            room.send(RoomMessageEventContent::text_plain(format!("old {n}")))
                .await
                .unwrap();
        }
        room
    }

    /// Waits until the worker lists a room (its list loads after the first sync, in parts).
    async fn listed(session: &mut Session, room_id: &str) {
        until(&mut session.events, 60, "the room in the list", |event| {
            matches!(event, MatrixEvent::Rooms(rooms) if rooms.iter().any(|room| room.id == room_id))
        })
        .await;
    }

    /// Opens a room; whether its first timeline shows messages.
    async fn open(session: &mut Session, room_id: &str, generation: u64) -> bool {
        session.handle.send(MatrixCmd::OpenRoom {
            room_id: room_id.to_owned(),
            generation,
        });
        let first = until(&mut session.events, 30, "the room's messages", |event| {
            matches!(event, MatrixEvent::Timeline { room_id: r, generation: g, .. } if r == room_id && *g == generation)
        })
        .await;
        matches!(first, MatrixEvent::Timeline { messages, .. } if !messages.is_empty())
    }

    /// 1. The homeserver restarts: the bar says offline once (after the grace), the sync
    ///    is not asked for in a hot loop meanwhile, and once it is back the sync is too,
    ///    with what was sent while it was down.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_homeserver_that_restarts_is_offline_once_then_synced_with_what_came() {
        let proxy = Proxy::start(&homeserver()).await;
        let mut session = log_in(&proxy, "restart", options(crate::matrix::SYNC_STALL)).await;
        let helper = helper().await;
        let room = room_with(&helper, 0).await;
        listed(&mut session, room.room_id().as_str()).await;
        open(&mut session, room.room_id().as_str(), 1).await;

        let before = proxy.seen(SYNC).len();
        // Long enough for the session loop's pauses of 1, 2 and 4 s between the starts.
        proxy.down_for(Duration::from_secs(15));
        let mut offline = 0;
        let mut tries = None;
        let mut arrived = false;
        tokio::time::sleep(Duration::from_secs(2)).await;
        room.send(RoomMessageEventContent::text_plain("while it was down"))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                match session.events.recv().await.expect("the worker stopped") {
                    MatrixEvent::Sync(SyncStatus::Offline) => offline += 1,
                    MatrixEvent::Sync(SyncStatus::Synced) if offline > 0 && tries.is_none() => {
                        tries = Some(proxy.seen(SYNC).len() - before);
                    }
                    MatrixEvent::Timeline { messages, .. }
                        if messages.iter().any(|m| m.body == "while it was down") =>
                    {
                        arrived = true;
                    }
                    _ => {}
                }
                if arrived && tries.is_some() {
                    return;
                }
            }
        })
        .await
        .expect("synced again, with what came meanwhile");
        assert_eq!(offline, 1, "offline once");
        // The sync's tries while it was down were refused: they count too. Each start of
        // the sync is two sliding syncs of up to three tries each (the SDK's
        // `retry_limit(3)`, half a second and a second apart), some 30 in the 15 s with the
        // pauses and some 60 without them; a hot loop makes hundreds.
        let refused = proxy.refused();
        let sync_refused = proxy.refused_on(SYNC);
        let tries = tries.unwrap_or_default() + sync_refused.len();
        assert!(!sync_refused.is_empty(), "the sync tried while it was down");
        assert!(
            tries <= 50,
            "no hot loop while it is down: {tries} tries of the sync, {} of them refused \
             ({refused} requests refused in all)",
            sync_refused.len()
        );
        // The session loop's own pauses between the starts (1 s, then 2 s, then 4 s) are
        // longer than the SDK's between its tries (at most a second).
        let longest = sync_refused
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .unwrap_or_default();
        assert!(
            longest >= Duration::from_millis(1800),
            "the sync pauses between its starts while it is down: the longest pause was \
             {longest:?}"
        );
        session.end().await;
        helper.end().await;
    }

    /// 2. Sync requests get no answer (a black-holed network): the app is told, the bar
    ///    goes offline, and the sync is started again until it is through.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_sync_that_hangs_is_told_and_started_again() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut session = log_in(&proxy, "stall", options(Duration::from_secs(5))).await;
        proxy.add(Rule::on(SYNC, Fault::Stall { after_head: false }).method("POST"));
        let trouble = until(&mut session.events, 30, "the stall told", |event| {
            matches!(event, MatrixEvent::SyncTrouble(_))
        })
        .await;
        let MatrixEvent::SyncTrouble(trouble) = trouble else {
            unreachable!()
        };
        assert_eq!(trouble.why, crate::logsafe::TIMED_OUT.to_string());
        until(&mut session.events, 30, "offline", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Offline))
        })
        .await;
        proxy.clear();
        until(&mut session.events, 60, "synced again", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        session.end().await;
    }

    /// 3. The server asks the sync to wait ten minutes (a 429): the wait is honoured no
    ///    longer than the watchdog lets a sync go without an answer, and the sync is
    ///    through once the server takes it again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_429_asking_for_ten_minutes_holds_the_sync_no_longer_than_the_watchdog() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut session = log_in(&proxy, "slowdown", options(Duration::from_secs(5))).await;
        proxy.add(
            Rule::on(
                SYNC,
                Fault::Status {
                    code: 429,
                    errcode: "M_LIMIT_EXCEEDED",
                    retry_after: Some(Duration::from_secs(600)),
                },
            )
            .method("POST"),
        );
        until(&mut session.events, 30, "the wait told", |event| {
            matches!(event, MatrixEvent::SyncTrouble(_))
        })
        .await;
        proxy.clear();
        until(&mut session.events, 60, "synced again", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        session.end().await;
    }

    /// 4. A message whose sending fails three times with 502 (the send queue's own
    ///    tries) and then on a reset goes out by itself while the sync is fine.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_message_sent_through_502s_and_a_reset_goes_out_by_itself() {
        let proxy = Proxy::start(&homeserver()).await;
        // A sync answer wakes the send retry: not after a long poll of 30 s.
        proxy.short_polls(Duration::from_secs(1));
        let mut session = log_in(&proxy, "send", options(crate::matrix::SYNC_STALL)).await;
        let helper = helper().await;
        let room_id = room_with(&helper, 0).await.room_id().to_string();
        listed(&mut session, &room_id).await;
        open(&mut session, &room_id, 1).await;
        let bad_gateway = Fault::Status {
            code: 502,
            errcode: "M_UNKNOWN",
            retry_after: None,
        };
        proxy.add(Rule::on("/send/", bad_gateway).method("PUT").times(3));
        proxy.add(
            Rule::on("/send/", Fault::Reset)
                .method("PUT")
                .after(3)
                .times(1),
        );
        session.handle.send(MatrixCmd::Send {
            room_id: room_id.clone(),
            message: Outgoing::Text {
                plain: "through the trouble".to_owned(),
                html: None,
                mentions: None,
            },
            reply_to: None,
            send: 1,
        });
        let mut said_failed = false;
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let MatrixEvent::Timeline { messages, .. } =
                    session.events.recv().await.expect("the worker stopped")
                else {
                    continue;
                };
                let Some(ours) = messages.iter().find(|m| m.body == "through the trouble") else {
                    continue;
                };
                if ours.state == SendState::Failed {
                    said_failed = true;
                    assert!(
                        ours.send_error
                            .as_deref()
                            .is_some_and(|why| why.ends_with("trying again")),
                        "{:?}",
                        ours.send_error
                    );
                }
                if ours.state == SendState::Sent && said_failed {
                    return;
                }
            }
        })
        .await
        .expect("the message went out by itself");
        assert!(proxy.seen("/send/").len() >= 5);
        session.end().await;
        helper.end().await;
    }

    /// 6. A page of older messages that fails (both tries of the request) is told as a
    ///    failure, not as the start of the room, and the next one loads.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_page_of_history_that_fails_is_told_and_the_next_one_loads() {
        // The room and its messages are there before the worker's first sync, which then
        // brings only the latest of them: older ones need a page from the server. (A room
        // the worker saw grow from its start has every message, and the start, at hand.)
        let helper = helper().await;
        let room_id = room_with(&helper, 60).await.room_id().to_string();
        let proxy = Proxy::start(&homeserver()).await;
        let mut session = log_in(&proxy, "paging", options(crate::matrix::SYNC_STALL)).await;
        // "Synced" may come before the room list has loaded.
        listed(&mut session, &room_id).await;
        // The first page of a timeline that shows nothing yet is asked for twice (see
        // `rooms::page_back`): wait for the latest messages the sync brings.
        if !open(&mut session, &room_id, 1).await {
            until(&mut session.events, 30, "the latest messages", |event| {
                matches!(event, MatrixEvent::Timeline { generation: 1, messages, .. } if !messages.is_empty())
            })
            .await;
        }
        let pages_before = proxy.seen("/messages").len();
        let bad_gateway = Fault::Status {
            code: 502,
            errcode: "M_UNKNOWN",
            retry_after: None,
        };
        proxy.add(Rule::on("/messages", bad_gateway).method("GET").times(2));
        session.handle.send(MatrixCmd::Paginate {
            room_id: room_id.clone(),
            generation: 1,
        });
        let answer = until(&mut session.events, 60, "the page's answer", |event| {
            matches!(
                event,
                MatrixEvent::PaginateFailed {
                    generation: 1,
                    newer: false
                } | MatrixEvent::Paginated { generation: 1, .. }
            )
        })
        .await;
        assert!(
            matches!(
                answer,
                MatrixEvent::PaginateFailed {
                    generation: 1,
                    newer: false
                }
            ),
            "a failed page is no start of the room: {answer:?} after {} requests for a page",
            proxy.seen("/messages").len() - pages_before
        );
        session.handle.send(MatrixCmd::Paginate {
            room_id: room_id.clone(),
            generation: 1,
        });
        until(&mut session.events, 60, "the next page", |event| {
            matches!(event, MatrixEvent::Paginated { generation: 1, .. })
        })
        .await;
        session.end().await;
        helper.end().await;
    }

    /// 7. Two sync answers the app cannot read: told, the sync sessions are started
    ///    anew (the repair: a request without `pos`), and it is through again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_two_sync_answers_that_cannot_be_read_bring_the_repair() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut session = log_in(&proxy, "corrupt", options(crate::matrix::SYNC_STALL)).await;
        // The room list's sync only: the encryption sync goes alongside, and two answers
        // spoilt at once end one run of the sync, not two.
        const ROOM_LIST: &str = "\"room-list\"";
        let room_list = |proxy: &Proxy| {
            proxy
                .seen(SYNC)
                .into_iter()
                .filter(|request| String::from_utf8_lossy(&request.body).contains(ROOM_LIST))
                .collect::<Vec<_>>()
        };
        let before = room_list(&proxy).len();
        proxy.add(
            Rule::on(SYNC, Fault::Corrupt)
                .method("POST")
                .body(ROOM_LIST)
                .times(2),
        );
        until(
            &mut session.events,
            60,
            "the second failure",
            |event| matches!(event, MatrixEvent::SyncTrouble(trouble) if trouble.in_a_row >= 2),
        )
        .await;
        until(&mut session.events, 60, "synced again", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        let after: Vec<_> = room_list(&proxy).into_iter().skip(before + 2).collect();
        assert!(
            after.iter().any(|request| !request.query.contains("pos=")),
            "a sync started anew, without its position"
        );
        session.end().await;
    }

    /// 8. A real sync answered with "unknown token, soft logout": the app asks to log in
    ///    again for the same device, and its local store stays.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_soft_logout_on_a_real_sync_keeps_the_device_and_its_store() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        let mut session = log_in(&proxy, "softlogout", options(crate::matrix::SYNC_STALL)).await;
        proxy.add(Rule::on(SYNC, Fault::SoftLogout).method("POST").times(1));
        let asked = until(
            &mut session.events,
            60,
            "the request to log in again",
            |event| {
                matches!(
                    event,
                    MatrixEvent::NeedReauth { .. } | MatrixEvent::NeedLogin { .. }
                )
            },
        )
        .await;
        let device_id = match &asked {
            MatrixEvent::NeedReauth { target, .. } => target.device_id.clone(),
            other => panic!("a soft logout keeps the device: {other:?}"),
        };
        assert!(session.paths.store_dir().exists(), "the store stays");
        let (_, password) = account();
        session.handle.send(MatrixCmd::ReauthPassword {
            password: password.into(),
        });
        until(&mut session.events, 60, "synced again", |event| {
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        let logins = proxy.seen("/login");
        let again = logins.last().expect("logged in again");
        assert!(
            String::from_utf8_lossy(&again.body).contains(&device_id),
            "the same device"
        );
        session.end().await;
    }
}
