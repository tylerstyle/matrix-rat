//! The MCP server from the outside: JSON-RPC lines in, lines out, against a `serve`
//! whose worker is a room played by the test (see `agent::testing::World`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, DuplexStream};

use super::Server;
use super::config::Config;
use super::look::CATCH_UP_PAGES;
use crate::agent::client;
use crate::agent::keep::Folder;
use crate::agent::proto::{self, LineReader, Msg, Read, Trust};
use crate::agent::testing::{Dir, EVE, ROOM_NAME, World, message};

/// A client of the MCP server, as the program that starts it would be one.
pub(super) struct Session {
    input: DuplexStream,
    output: LineReader<DuplexStream>,
    server: tokio::task::JoinHandle<()>,
    pub(super) server_ref: Arc<Server>,
    next_id: u64,
}

impl Session {
    /// A server for the room by its name; with a user, one that takes only what is
    /// verified as that user's.
    pub(super) fn start(socket: std::path::PathBuf, from: Option<&str>) -> Self {
        Self::start_trusting(socket, from, Trust::Verified)
    }

    pub(super) fn start_trusting(
        socket: std::path::PathBuf,
        from: Option<&str>,
        trust: Trust,
    ) -> Self {
        Self::start_with(socket, from, trust, None)
    }

    /// A server whose waits read the room again that often (else: once a minute,
    /// which no test waits for).
    pub(super) fn start_relooking(
        socket: std::path::PathBuf,
        from: Option<&str>,
        relook: Duration,
    ) -> Self {
        Self::start_with(socket, from, Trust::Verified, Some(relook))
    }

    fn start_with(
        socket: std::path::PathBuf,
        from: Option<&str>,
        trust: Trust,
        relook: Option<Duration>,
    ) -> Self {
        Self::start_for(socket, from.as_slice(), trust, relook)
    }

    /// A server for the user with these accounts (`--from` once for each).
    pub(super) fn start_for(
        socket: std::path::PathBuf,
        users: &[&str],
        trust: Trust,
        relook: Option<Duration>,
    ) -> Self {
        Self::start_media(socket, users, trust, relook, None)
    }

    /// One that has a folder for files as well.
    pub(super) fn start_media(
        socket: std::path::PathBuf,
        users: &[&str],
        trust: Trust,
        relook: Option<Duration>,
        media: Option<&Dir>,
    ) -> Self {
        Self::start_files(socket, users, trust, relook, media, &[])
    }

    /// One that has folders to send files from as well.
    pub(super) fn start_files(
        socket: std::path::PathBuf,
        users: &[&str],
        trust: Trust,
        relook: Option<Duration>,
        media: Option<&Dir>,
        send: &[std::path::PathBuf],
    ) -> Self {
        let config = Config {
            socket,
            profile: "bot".into(),
            room: ROOM_NAME.into(),
            name: "builder".into(),
            from: users.iter().map(|user| (*user).to_owned()).collect(),
            trust,
            media: media.map(|dir| Arc::new(Folder::open(dir.path()).unwrap())),
            send: client::send_folders_arg(send).unwrap(),
        };
        let mut server =
            Server::new(config).with_waits(Duration::from_millis(1500), Duration::from_millis(50));
        if let Some(relook) = relook {
            server = server.with_relook(relook);
        }
        let server = Arc::new(server);
        let (input, server_input) = tokio::io::duplex(64 * 1024);
        let (server_output, output) = tokio::io::duplex(64 * 1024);
        let server_ref = Arc::clone(&server);
        Self {
            input,
            output: LineReader::new(output, 8 * 1024 * 1024),
            server: tokio::spawn(server.run(server_input, server_output)),
            server_ref,
            next_id: 0,
        }
    }

    pub(super) async fn say_line(&mut self, line: &str) {
        self.input
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    pub(super) async fn say(&mut self, message: Value) {
        self.say_line(&message.to_string()).await;
    }

    /// The next line the server writes, if one comes within `limit`.
    pub(super) async fn hear_within(&mut self, limit: Duration) -> Option<Value> {
        match tokio::time::timeout(limit, self.output.next(None, None)).await {
            Ok(Ok(Read::Line(line))) => {
                Some(serde_json::from_str(&line).expect("the server writes JSON"))
            }
            Ok(other) => panic!("the server's output ended: {other:?}"),
            Err(_) => None,
        }
    }

    pub(super) async fn hear(&mut self) -> Value {
        self.hear_within(Duration::from_secs(20))
            .await
            .expect("the server answers in time")
    }

    /// Sends a request and gives it an id.
    pub(super) async fn ask(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.say(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        id
    }

    /// The answer to the request `id`; what is told on the way to it (progress) is
    /// collected.
    pub(super) async fn answer(&mut self, id: u64) -> (Value, Vec<Value>) {
        let mut told = Vec::new();
        loop {
            let message = self.hear().await;
            if message.get("id") == Some(&json!(id)) {
                assert_eq!(message["jsonrpc"], "2.0");
                return (message, told);
            }
            assert!(
                message.get("id").is_none(),
                "an answer to another request: {message}"
            );
            told.push(message);
        }
    }

    pub(super) async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params).await;
        self.answer(id).await.0
    }

    /// Starts a tool call.
    pub(super) async fn begin(&mut self, tool: &str, arguments: Value) -> u64 {
        self.ask(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
        .await
    }

    /// The result of the tool call `id`: whether it is an error, and what it says
    /// (JSON, if it is not an error).
    pub(super) async fn result(&mut self, id: u64) -> (bool, Value) {
        let (answer, _) = self.answer(id).await;
        let result = answer
            .get("result")
            .unwrap_or_else(|| panic!("no result: {answer}"));
        let content = result["content"].as_array().expect("content");
        assert_eq!(content.len(), 1, "{result}");
        assert_eq!(content[0]["type"], "text");
        let text = content[0]["text"].as_str().expect("text");
        let is_error = result["isError"].as_bool().expect("isError");
        if is_error {
            (true, Value::String(text.to_owned()))
        } else {
            // Compact JSON, on one line.
            assert!(!text.contains('\n'), "{text}");
            (
                false,
                serde_json::from_str(text).expect("the tool hands out JSON"),
            )
        }
    }

    pub(super) async fn call(&mut self, tool: &str, arguments: Value) -> (bool, Value) {
        let id = self.begin(tool, arguments).await;
        self.result(id).await
    }

    /// A call that must work.
    pub(super) async fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        match self.call(tool, arguments).await {
            (false, payload) => payload,
            (true, told) => panic!("{tool} failed: {told}"),
        }
    }

    /// A call that the tool must refuse; what it says.
    pub(super) async fn refused(&mut self, tool: &str, arguments: Value) -> String {
        match self.call(tool, arguments).await {
            (true, told) => told.as_str().unwrap().to_owned(),
            (false, payload) => panic!("{tool} was not refused: {payload}"),
        }
    }

    /// Closes the input and waits for the server to end, as it must.
    pub(super) async fn end(self) {
        drop(self.input);
        tokio::time::timeout(Duration::from_secs(5), self.server)
            .await
            .expect("the server ends when its input does")
            .unwrap();
    }
}

/// Starts a `wait_for_message` and returns once it is waiting: it listens, and has
/// looked at what the room holds.
pub(super) async fn begin_wait(session: &mut Session, world: &World, arguments: Value) -> u64 {
    let reads = world.reads();
    let id = session.begin("wait_for_message", arguments).await;
    world.until_reads(reads + 1).await;
    id
}

pub(super) fn ids(payload: &Value) -> Vec<&str> {
    payload["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["event_id"].as_str().expect("event_id"))
        .collect()
}

/// A server for the room by its name whose `serve` is nowhere: for what it does
/// without one.
pub(super) fn lone_server(dir: &Dir) -> Server {
    server_at(dir.path().join("none.sock"))
}

/// A server that talks to the `serve` at `socket`, for the test to call its parts.
pub(super) fn server_at(socket: std::path::PathBuf) -> Server {
    Server::new(Config {
        socket,
        profile: "bot".into(),
        room: ROOM_NAME.into(),
        name: "builder".into(),
        from: Vec::new(),
        trust: Trust::Verified,
        media: None,
        send: None,
    })
}

/// So much of someone else's that one read does not reach past it: `count` messages.
pub(super) fn chatter(prefix: &str, count: usize) -> Vec<Msg> {
    (0..count)
        .map(|n| message(&format!("${prefix}{n}"), EVE, "chatter"))
        .collect()
}

/// As much as a look reads in all, and one more.
pub(super) fn flood(prefix: &str) -> Vec<Msg> {
    chatter(prefix, proto::READ_MAX * (1 + CATCH_UP_PAGES) + 1)
}
