//! A fault proxy between the app and the test homeserver: it passes requests on
//! and breaks some of them on purpose, the way a network and a homeserver in trouble do,
//! so that what the app says and does then can be checked against a real server.
//!
//! One request per connection (`Connection: close` both ways). Rules pick requests by
//! method, a part of the path and a part of the body, from the `after`-th on and for
//! `times` of them; the first rule with a fault for a request decides. `down_for` is a restart of the
//! homeserver: connections that wait are reset, new ones are refused until it is over.
//! `tokens` sets what login answers hand out of refresh tokens, so that a test of the
//! session's end runs the same on a server that gives them (Tuwunel) and one that does not
//! (Continuwuity).
//!
//! The tests are ignored (they need `scripts/dev-homeserver.sh`); run them with
//! `cargo test chaos -- --ignored --test-threads=1`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};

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
    /// Passed on; the answer comes once the test lets it ([`Proxy::lets_go`]).
    Held,
    /// Not passed on: 200 with a body that is no JSON.
    Corrupt,
    /// Not passed on: 200 with this body.
    Says(&'static str),
    /// Not passed on: 401 `M_UNKNOWN_TOKEN` with `soft_logout: true`.
    SoftLogout,
}

/// What login answers hand out of refresh tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tokens {
    /// What the server gave.
    #[default]
    AsGiven,
    /// None: the server's is taken out, as if it gave none.
    Hidden,
    /// One: the server's if it gave one, else one of the proxy's, whose refresh the proxy
    /// answers itself with the access token there was (which the server still takes).
    Given,
}

/// How the proxy's own refresh tokens begin.
const OWN_REFRESH: &str = "chaos-refresh-";

/// An answer the client got whole (but for faults, which the rules tell).
#[derive(Clone)]
pub(super) struct Answer {
    pub path: String,
    pub status: u16,
    /// From the server; `false`: the proxy's own refresh.
    pub from_server: bool,
    /// Its body as the client got it; empty for syncs (they are many and large).
    pub body: Vec<u8>,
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

impl Request {
    /// The access token it was sent with.
    pub(super) fn token(&self) -> Option<String> {
        self.head.iter().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("authorization")
                .then(|| value.trim().strip_prefix("Bearer "))
                .flatten()
                .map(str::to_owned)
        })
    }

    fn is_login(&self) -> bool {
        self.method == "POST" && self.path.ends_with("/login")
    }

    /// Whether it asks to refresh one of the proxy's own refresh tokens.
    fn is_own_refresh(&self) -> bool {
        self.method == "POST"
            && self.path.ends_with("/refresh")
            && serde_json::from_slice::<serde_json::Value>(&self.body).is_ok_and(|body| {
                body["refresh_token"]
                    .as_str()
                    .is_some_and(|token| token.starts_with(OWN_REFRESH))
            })
    }
}

#[derive(Default)]
struct State {
    rules: Vec<Rule>,
    seen: Vec<Request>,
    /// In the order the proxy had them.
    answers: Vec<Answer>,
    tokens: Tokens,
    /// The access token of the last login answer the proxy gave a refresh token of its
    /// own to, and how many it made.
    own_access: Option<String>,
    own_refreshes: usize,
    /// When each request refused while the homeserver was "down" came, and its path
    /// (empty: none came). Never in `seen`: they got no further.
    refused: Vec<(tokio::time::Instant, String)>,
    /// The longest a sync request may wait for news (`short_polls`).
    poll_cap: Option<Duration>,
    /// Told for each answer that is let go ([`Fault::Held`]).
    let_go: Arc<Notify>,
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

    /// From here on no sync gets an answer. No news of rooms or of the account's data is under
    /// way then: the room list, whose connection alone brings them, asks again once it has taken
    /// an answer in, and it is that question which hangs.
    pub(super) async fn hold_sync(&self) {
        let asked = |state: &State| {
            let seen = state.seen.iter();
            seen.filter(|request| request.path.contains("/sync"))
                .filter(|sync| String::from_utf8_lossy(&sync.body).contains("\"room-list\""))
                .count()
        };
        // In one go: a question that came in between would be counted, and hang.
        let before = {
            let mut state = self.state.lock().unwrap();
            let hangs = Rule::on("/sync", Fault::Stall { after_head: false }).method("POST");
            state.rules.push(hangs);
            asked(&state)
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            while asked(&self.state.lock().unwrap()) == before {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the room list asked again");
    }

    pub(super) fn clear(&self) {
        self.state.lock().unwrap().rules.clear();
    }

    /// An answer that is held ([`Fault::Held`]) goes to the client, or the next one if there is none yet.
    pub(super) fn lets_go(&self) {
        self.state.lock().unwrap().let_go.notify_one();
    }

    /// What login answers from now on hand out of refresh tokens.
    pub(super) fn tokens(&self, tokens: Tokens) {
        self.state.lock().unwrap().tokens = tokens;
    }

    /// The answers so far to requests whose path has `path` in it, in the order the proxy
    /// had them.
    pub(super) fn answers(&self, path: &str) -> Vec<Answer> {
        let state = self.state.lock().unwrap();
        state
            .answers
            .iter()
            .filter(|answer| answer.path.contains(path))
            .cloned()
            .collect()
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
    let (fault, poll_cap, tokens) = {
        let mut state = state.lock().unwrap();
        state.seen.push(request.clone());
        // Each rule counts every request it matches, also those an earlier rule took.
        let picked: Vec<Option<Fault>> = state
            .rules
            .iter_mut()
            .map(|rule| rule.picks(&request))
            .collect();
        let fault = picked.into_iter().flatten().next();
        (fault, state.poll_cap, state.tokens)
    };
    let mut request = match poll_cap {
        Some(cap) if request.path.contains("/sync") => capped(request, cap),
        _ => request,
    };
    if tokens != Tokens::AsGiven && request.is_login() {
        // A login answer the proxy changes must come plain.
        request.head.retain(|line| {
            !line
                .split_once(':')
                .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("accept-encoding"))
        });
    }
    let work = answer(&mut client, &upstream, &request, fault, &state);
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

/// The status an answer's head names (`HTTP/1.1 200 OK`; 0: none).
fn status_of(head: &[u8]) -> u16 {
    String::from_utf8_lossy(head)
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

/// The body of an answer whose head says it comes in chunks, whole; `None`: it came as
/// it is (or its chunks are cut off).
fn unchunked(head: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    let head = String::from_utf8_lossy(head);
    let chunked = head.split("\r\n").any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    chunked.then(|| dechunked(body)).flatten()
}

/// A body in chunks, whole; `None`: it is cut off. (An answer is read whole first, by
/// `fetch`; a request's body is read as it comes, by `dechunk`.)
fn dechunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_line = String::from_utf8_lossy(&data[..line_end]).into_owned();
        let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(body);
        }
        body.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

/// An answer's head (as `fetch` gives it) for a body of `length`, sent whole.
fn reheaded(head: &[u8], length: usize) -> Vec<u8> {
    let text = String::from_utf8_lossy(head).into_owned();
    let mut out = String::new();
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        let name = line.split(':').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
        {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(&format!("Content-Length: {length}\r\n\r\n"));
    out.into_bytes()
}

/// A login answer as `tokens` has it (`None`: as it came).
fn login_with(tokens: Tokens, body: &[u8], state: &Mutex<State>) -> Option<Vec<u8>> {
    let mut answer: serde_json::Value = serde_json::from_slice(body).ok()?;
    let fields = answer.as_object_mut()?;
    match tokens {
        Tokens::AsGiven => return None,
        Tokens::Hidden => {
            fields.remove("refresh_token")?;
            fields.remove("expires_in_ms");
        }
        Tokens::Given => {
            if fields.contains_key("refresh_token") {
                return None;
            }
            let access = fields.get("access_token")?.as_str()?.to_owned();
            let mut state = state.lock().unwrap();
            state.own_refreshes += 1;
            fields.insert(
                "refresh_token".to_owned(),
                format!("{OWN_REFRESH}{}", state.own_refreshes).into(),
            );
            state.own_access = Some(access);
        }
    }
    serde_json::to_vec(&answer).ok()
}

async fn answer(
    client: &mut TcpStream,
    upstream: &str,
    request: &Request,
    fault: Option<Fault>,
    state: &Mutex<State>,
) {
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
        Some(Fault::Corrupt | Fault::Says(_)) => {
            let body = match fault {
                Some(Fault::Says(body)) => body,
                _ => "{\"pos\": this is no json",
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body.as_bytes()).await;
        }
        Some(Fault::Stall { after_head: false }) => until_closed(client).await,
        None if request.is_own_refresh() => {
            // The server knows nothing of this refresh token: the proxy refreshes, with the
            // access token the server gave, and hands out its next own refresh token.
            let body = {
                let mut state = state.lock().unwrap();
                state.own_refreshes += 1;
                let body = serde_json::json!({
                    "access_token": state.own_access.clone().unwrap(),
                    "refresh_token": format!("{OWN_REFRESH}{}", state.own_refreshes),
                })
                .to_string();
                state.answers.push(Answer {
                    path: request.path.clone(),
                    status: 200,
                    from_server: false,
                    body: body.clone().into_bytes(),
                });
                body
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = client.write_all(head.as_bytes()).await;
            let _ = client.write_all(body.as_bytes()).await;
        }
        other => {
            let Some((head, body)) = fetch(upstream, request).await else {
                return;
            };
            if let Some(Fault::Held) = other {
                let let_go = state.lock().unwrap().let_go.clone();
                tokio::select! {
                    () = let_go.notified() => {}
                    () = until_closed(client) => return,
                }
            }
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
                    let (mut head, mut body) = (head, body);
                    let status = status_of(&head);
                    let tokens = state.lock().unwrap().tokens;
                    let whole = unchunked(&head, &body);
                    let whole = whole.as_deref().unwrap_or(&body);
                    let changed = (status == 200 && request.is_login())
                        .then(|| login_with(tokens, whole, state))
                        .flatten();
                    let kept = if request.path.contains("/sync") {
                        Vec::new()
                    } else {
                        changed.clone().unwrap_or_else(|| whole.to_vec())
                    };
                    if let Some(changed) = changed {
                        head = reheaded(&head, changed.len());
                        body = changed;
                    }
                    // Kept before the client has it: a test that looks then finds it.
                    state.lock().unwrap().answers.push(Answer {
                        path: request.path.clone(),
                        status,
                        from_server: true,
                        body: kept,
                    });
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

    use super::{Answer, Fault, Proxy, Request, Rule, Tokens};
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

    /// The server has answered by then. So a test can do something in between, however long that takes.
    #[tokio::test]
    async fn a_held_answer_comes_once_it_is_let_go() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        let answers = tokio::spawn(async move {
            let (mut asks, _) = server.accept().await.unwrap();
            super::read_request(&mut asks).await.expect("a request");
            let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
            asks.write_all(answer).await.unwrap();
        });
        let proxy = Proxy::start(&format!("http://{address}")).await;
        proxy.add(Rule::on("/held", Fault::Held));
        let there = proxy.url.trim_start_matches("http://").to_owned();
        let mut client = tokio::net::TcpStream::connect(&there).await.unwrap();
        let asks = b"GET /held HTTP/1.1\r\nHost: x\r\n\r\n";
        client.write_all(asks).await.unwrap();
        answers.await.unwrap();
        let mut answer = Vec::new();
        let soon = Duration::from_millis(200);
        let early = tokio::time::timeout(soon, client.read_buf(&mut answer));
        assert!(early.await.is_err(), "it came too early");
        proxy.lets_go();
        let whole = tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut answer));
        whole.await.expect("it is let go").unwrap();
        assert!(answer.ends_with(b"\r\n\r\n{}"));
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

    /// An answer's body is read as chunks only when its head says it comes in them: a
    /// body that only looks like chunks stays as it came.
    #[test]
    fn an_answer_is_read_as_chunks_only_when_its_head_says_so() {
        let body = b"5\r\nhello\r\n0\r\n\r\n";
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        let sized = b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n";
        assert_eq!(
            super::unchunked(chunked, body).as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(super::unchunked(sized, body), None);
        assert_eq!(super::unchunked(chunked, b"5\r\nhel"), None, "cut off");
    }

    /// A login answer hands out what a test asks for of refresh tokens: none, when it hides
    /// them; the server's when it gave one, else one of the proxy's.
    #[test]
    fn a_login_answer_hands_out_the_refresh_tokens_a_test_asks_for() {
        let state = std::sync::Mutex::new(super::State::default());
        let given =
            br#"{"access_token":"a","device_id":"D","refresh_token":"r","expires_in_ms":5}"#;
        let none = br#"{"access_token":"a","device_id":"D"}"#;
        let json = |body: Vec<u8>| serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        assert!(super::login_with(Tokens::AsGiven, given, &state).is_none());
        assert_eq!(
            json(super::login_with(Tokens::Hidden, given, &state).unwrap()),
            serde_json::json!({ "access_token": "a", "device_id": "D" })
        );
        assert!(super::login_with(Tokens::Hidden, none, &state).is_none());
        assert!(
            super::login_with(Tokens::Given, given, &state).is_none(),
            "the server's stays"
        );
        let own = json(super::login_with(Tokens::Given, none, &state).unwrap());
        assert_eq!(own["refresh_token"], "chaos-refresh-1");
        assert_eq!(state.lock().unwrap().own_access.as_deref(), Some("a"));
    }

    /// Through the proxy, from a server that gives no refresh token: the login answer has
    /// one of the proxy's (sent whole, with its length, though the server sent it in
    /// chunks), and the proxy answers its refresh itself, with the access token there was
    /// and a new refresh token, without asking the server.
    #[tokio::test]
    async fn the_proxy_answers_the_refresh_of_its_own_refresh_tokens_itself() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = server.local_addr().unwrap().to_string();
        let asked = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                counted.fetch_add(1, SeqCst);
                let _ = super::read_request(&mut stream).await;
                let body = r#"{"access_token":"real","device_id":"D"}"#;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        let proxy = Proxy::start(&upstream).await;
        proxy.tokens(Tokens::Given);
        let address = proxy.url.trim_start_matches("http://").to_owned();
        let post = |path: &str, body: &str| {
            let address = address.clone();
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            async move {
                let mut client = tokio::net::TcpStream::connect(&address).await.unwrap();
                client.write_all(request.as_bytes()).await.unwrap();
                let mut answer = Vec::new();
                client.read_to_end(&mut answer).await.unwrap();
                let end = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let head = String::from_utf8_lossy(&answer[..end]).to_ascii_lowercase();
                let body: serde_json::Value = serde_json::from_slice(&answer[end + 4..]).unwrap();
                (head, body)
            }
        };
        let (head, login) = post("/_matrix/client/v3/login", "{}").await;
        assert_eq!(login["refresh_token"], "chaos-refresh-1");
        assert_eq!(login["access_token"], "real");
        assert!(!head.contains("transfer-encoding"));
        let (_, refreshed) = post(
            "/_matrix/client/v3/refresh",
            r#"{"refresh_token":"chaos-refresh-1"}"#,
        )
        .await;
        assert_eq!(
            refreshed,
            serde_json::json!({ "access_token": "real", "refresh_token": "chaos-refresh-2" })
        );
        assert_eq!(asked.load(SeqCst), 1, "the server is not asked to refresh");
        let answers: Vec<_> = proxy
            .answers("")
            .iter()
            .map(|answer| (answer.from_server, answer.status))
            .collect();
        assert_eq!(answers, [(true, 200), (false, 200)]);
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
        /// The rooms the worker had listed when its sync was through.
        listed: Vec<String>,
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
            listed: Vec::new(),
        };
        // "Synced" stands for an answer of the server, and what that brought may be listed
        // before it.
        let listed = &mut session.listed;
        until(&mut session.events, 90, "the first sync", |event| {
            if let MatrixEvent::Rooms(rooms) = event {
                *listed = rooms.iter().map(|room| room.id.clone()).collect();
            }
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

    /// Waits until the worker lists a room (its list loads with and after the first sync, in
    /// parts).
    async fn listed(session: &mut Session, room_id: &str) {
        if session.listed.iter().any(|room| room == room_id) {
            return;
        }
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
        let room_id = room_with(&helper, 80).await.room_id().to_string();
        let proxy = Proxy::start(&homeserver()).await;
        let mut session = log_in(&proxy, "paging", options(crate::matrix::SYNC_STALL)).await;
        listed(&mut session, &room_id).await;
        // The first page of a timeline that shows nothing yet is asked for twice (see
        // `rooms::page_back`), so the page that fails comes only once messages are there. A room
        // that opens empty is asked for them, as the app does: the sync may have brought them
        // before the SDK cleared the room (see `asks_for_older`). That page is waited for as
        // well, so that it is not the one that fails; 80 messages are more than the sync (20)
        // and that page (40) bring together.
        if !open(&mut session, &room_id, 1).await {
            session.handle.send(MatrixCmd::Paginate {
                room_id: room_id.clone(),
                generation: 1,
            });
            let (mut shown, mut answered) = (false, false);
            until(&mut session.events, 60, "the latest messages", |event| {
                match event {
                    MatrixEvent::Timeline {
                        generation: 1,
                        messages,
                        ..
                    } => shown = !messages.is_empty(),
                    MatrixEvent::Paginated {
                        generation: 1,
                        reached_start,
                    } => {
                        assert!(
                            !reached_start,
                            "nothing older is left for the page that fails"
                        );
                        answered = true;
                    }
                    _ => {}
                }
                shown && answered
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

    /// The device a login answer names.
    fn device_in(login: &Answer) -> String {
        let answer: serde_json::Value = serde_json::from_slice(&login.body).unwrap();
        answer["device_id"].as_str().expect("a device").to_owned()
    }

    /// The device the server says `token` is of, asked straight.
    async fn device_of(token: &str) -> String {
        let upstream = homeserver()
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_owned();
        let path = "/_matrix/client/v3/account/whoami";
        let request = Request {
            method: "GET".to_owned(),
            path: path.to_owned(),
            query: String::new(),
            head: vec![
                format!("GET {path} HTTP/1.1"),
                format!("Authorization: Bearer {token}"),
            ],
            body: Vec::new(),
        };
        let (head, body) = super::fetch(&upstream, &request).await.expect("an answer");
        assert_eq!(super::status_of(&head), 200, "the server takes the token");
        let body = super::unchunked(&head, &body).unwrap_or(body);
        let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
        answer["device_id"].as_str().expect("a device").to_owned()
    }

    /// The access token the latest sync request was sent with.
    fn sync_token(proxy: &Proxy) -> String {
        let syncs = proxy.seen(SYNC);
        syncs.last().and_then(Request::token).unwrap_or_else(|| {
            let with = syncs.iter().filter(|sync| sync.token().is_some()).count();
            panic!("a sync with a token: {with} of {} had one", syncs.len())
        })
    }

    /// Fails on a request to log in again, or a logout.
    fn no_new_login(event: &MatrixEvent) {
        assert!(
            !matches!(
                event,
                MatrixEvent::NeedReauth { .. }
                    | MatrixEvent::NeedLogin { .. }
                    | MatrixEvent::LoggedOut
            ),
            "no new login is asked for: {event:?}"
        );
    }

    /// Waits up to `secs` for `done`, failing on a request to log in again meanwhile.
    async fn quietly(session: &mut Session, secs: u64, what: &str, mut done: impl FnMut() -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(secs);
        while !done() {
            assert!(
                tokio::time::Instant::now() < end,
                "timed out waiting for {what}"
            );
            if let Ok(event) =
                tokio::time::timeout(Duration::from_millis(100), session.events.recv()).await
            {
                no_new_login(&event.expect("the worker stopped"));
            }
        }
    }

    /// Waits for a request to log in again after a soft logout, for `device_id`; logs in
    /// again and waits until the sync is through, then checks that the login was for the
    /// same device.
    async fn logged_in_again_for(session: &mut Session, proxy: &Proxy, device_id: &str) {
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
        match &asked {
            MatrixEvent::NeedReauth { target, .. } => {
                assert_eq!(target.device_id, device_id, "the same device");
            }
            other => panic!("a soft logout keeps the device: {other:?}"),
        }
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
        assert_eq!(logins.len(), 2, "logged in once again");
        assert!(
            String::from_utf8_lossy(&logins[1].body).contains(device_id),
            "for the same device"
        );
    }

    /// 8. A real sync answered with "unknown token, soft logout" in a session with a
    ///    refresh token: the token is refreshed once, quietly, for the same device; no new
    ///    login is asked for, the store stays, the sync goes on, and a restart takes up the
    ///    refreshed session. A server that gives refresh tokens (Tuwunel) refreshes itself;
    ///    for one that gives none (Continuwuity) the proxy hands out one and answers its
    ///    refresh. (This test asked to log in again, and so failed on Tuwunel 2.1.)
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_soft_logout_with_a_refresh_token_is_refreshed_quietly_for_the_same_device() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        proxy.tokens(Tokens::Given);
        let mut session = log_in(&proxy, "refresh", options(crate::matrix::SYNC_STALL)).await;
        let device_id = device_in(&proxy.answers("/login")[0]);
        // "Synced" may come before the first sync's answer (it says the sync runs).
        quietly(&mut session, 30, "a sync the server answered", || {
            proxy
                .answers(SYNC)
                .iter()
                .any(|answer| answer.status == 200)
        })
        .await;
        let before = sync_token(&proxy);
        proxy.add(Rule::on(SYNC, Fault::SoftLogout).method("POST").times(1));
        until(
            &mut session.events,
            60,
            "the refreshed tokens saved",
            |event| {
                no_new_login(event);
                matches!(event, MatrixEvent::SessionSaved(true))
            },
        )
        .await;
        // The sync goes on: syncs the server answered after the refresh.
        let synced_after = |proxy: &Proxy| {
            let answers = proxy.answers("");
            let Some(at) = answers
                .iter()
                .position(|answer| answer.path.ends_with("/refresh"))
            else {
                return 0;
            };
            answers[at..]
                .iter()
                .filter(|answer| answer.path.contains(SYNC) && answer.status == 200)
                .count()
        };
        quietly(&mut session, 60, "three syncs after the refresh", || {
            synced_after(&proxy) >= 3
        })
        .await;
        let refreshes = proxy.answers("/refresh");
        assert_eq!(proxy.seen("/refresh").len(), 1, "refreshed once");
        assert_eq!(refreshes[0].status, 200);
        let now = sync_token(&proxy);
        // The server's refresh gives a new access token; the proxy's keeps the one there was.
        assert_eq!(now != before, refreshes[0].from_server, "the token in use");
        assert_eq!(device_of(&now).await, device_id, "the same device");
        assert!(session.paths.store_dir().exists(), "the store stays");
        assert_eq!(proxy.seen("/login").len(), 1, "no new login");
        // A restart takes up the refreshed session: its syncs go with the refreshed token,
        // with no new refresh and no new login. (A session file with the tokens from before
        // would start with the old access token, and the server may have taken that back
        // with its refresh token.)
        session.handle.send(MatrixCmd::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            while session.events.recv().await.is_some() {}
        })
        .await;
        let answered = |proxy: &Proxy| {
            proxy
                .answers(SYNC)
                .iter()
                .filter(|answer| answer.status == 200)
                .count()
        };
        let before_restart = answered(&proxy);
        let (handle, events) =
            spawn_with(session.paths.clone(), options(crate::matrix::SYNC_STALL));
        session.handle = handle;
        session.events = events;
        quietly(&mut session, 90, "two syncs after a restart", || {
            answered(&proxy) >= before_restart + 2
        })
        .await;
        assert_eq!(
            sync_token(&proxy),
            now,
            "the refreshed token after a restart"
        );
        assert_eq!(
            proxy.seen("/refresh").len(),
            1,
            "no refresh after a restart"
        );
        assert_eq!(
            proxy.seen("/login").len(),
            1,
            "no new login after a restart"
        );
        eprintln!(
            "chaos: refreshed by the {}",
            if refreshes[0].from_server {
                "server"
            } else {
                "proxy"
            }
        );
        session.end().await;
    }

    /// 9. The same in a session without a refresh token (Continuwuity gives none; the
    ///    proxy takes the server's out of the login answer): the app asks to log in again
    ///    for the same device, and its local store stays.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_soft_logout_without_a_refresh_token_asks_to_log_in_again_for_the_same_device()
    {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        proxy.tokens(Tokens::Hidden);
        let mut session = log_in(&proxy, "softlogout", options(crate::matrix::SYNC_STALL)).await;
        let login = &proxy.answers("/login")[0];
        assert!(
            !String::from_utf8_lossy(&login.body).contains("refresh_token"),
            "no refresh token"
        );
        let device_id = device_in(login);
        proxy.add(Rule::on(SYNC, Fault::SoftLogout).method("POST").times(1));
        logged_in_again_for(&mut session, &proxy, &device_id).await;
        assert!(proxy.seen("/refresh").is_empty(), "nothing to refresh");
        session.end().await;
    }

    /// 10. A refresh answered with "unknown token, soft logout" (agy's): the app asks to
    ///     log in again for the same device, after that one refresh, and its local store
    ///     stays.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_refresh_answered_with_a_soft_logout_asks_to_log_in_again_for_the_same_device()
    {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        proxy.tokens(Tokens::Given);
        let mut session = log_in(&proxy, "refused", options(crate::matrix::SYNC_STALL)).await;
        let device_id = device_in(&proxy.answers("/login")[0]);
        proxy.add(
            Rule::on("/refresh", Fault::SoftLogout)
                .method("POST")
                .times(1),
        );
        proxy.add(Rule::on(SYNC, Fault::SoftLogout).method("POST").times(1));
        logged_in_again_for(&mut session, &proxy, &device_id).await;
        assert_eq!(proxy.seen("/refresh").len(), 1, "one refresh, refused");
        session.end().await;
    }

    /// 11. A refresh that fails (a 502 on each try) is told, as trouble of the token's
    ///     refresh, never as a logout, and the sync is through again once the server is.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
    async fn chaos_a_refresh_that_fails_is_told_and_asks_for_no_new_login() {
        let proxy = Proxy::start(&homeserver()).await;
        proxy.short_polls(Duration::from_secs(1));
        proxy.tokens(Tokens::Given);
        let mut session = log_in(&proxy, "refreshfails", options(crate::matrix::SYNC_STALL)).await;
        let bad_gateway = Fault::Status {
            code: 502,
            errcode: "M_UNKNOWN",
            retry_after: None,
        };
        proxy.add(Rule::on("/refresh", bad_gateway).method("POST"));
        // The room list's sync only, so that each failure is one refresh's.
        proxy.add(
            Rule::on(SYNC, Fault::SoftLogout)
                .method("POST")
                .body("\"room-list\""),
        );
        let told = until(&mut session.events, 60, "the second failure", |event| {
            no_new_login(event);
            matches!(event, MatrixEvent::SyncTrouble(trouble) if trouble.in_a_row >= 2)
        })
        .await;
        let MatrixEvent::SyncTrouble(trouble) = told else {
            unreachable!()
        };
        assert_eq!(trouble.why, "token refresh");
        assert!(!proxy.seen("/refresh").is_empty());
        proxy.clear();
        until(&mut session.events, 60, "synced again", |event| {
            no_new_login(event);
            matches!(event, MatrixEvent::Sync(SyncStatus::Synced))
        })
        .await;
        assert_eq!(proxy.seen("/login").len(), 1, "no new login");
        assert!(session.paths.store_dir().exists(), "the store stays");
        session.end().await;
    }
}
