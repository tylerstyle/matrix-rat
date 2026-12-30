//! The protocol on standard input and output, JSON-RPC: one message on each line. Lines are
//! read and answered, and tool calls run beside each other and can be cancelled.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::{self, AbortHandle, JoinError, JoinSet};

use super::Server;
use crate::agent::proto::{LineReader, Read};

/// The protocol revisions spoken, newest first.
pub const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The longest line read from the client.
pub(super) const MAX_LINE: usize = 1024 * 1024;

/// Tool calls running at once.
const MAX_CALLS: usize = 8;

/// How long a line may take to be written: a client that no longer reads what it is
/// told (it hangs, or has gone without closing its end) ends the server.
pub(super) const WRITE_STALL: Duration = Duration::from_secs(10);

// JSON-RPC's error codes.
const PARSE_ERROR: i64 = -32700;

const INVALID_REQUEST: i64 = -32600;

const METHOD_NOT_FOUND: i64 = -32601;

pub(super) const INVALID_PARAMS: i64 = -32602;

const INTERNAL_ERROR: i64 = -32603;

/// What a line from the client leads to.
enum Action {
    Reply(String),
    Call {
        id: Value,
        params: Value,
    },
    /// Stop the call with this id (as [`key`] writes it).
    Cancel(String),
    Nothing,
}

/// A tool call at work: how to stop it, and the id of its request as it came.
struct Call {
    handle: AbortHandle,
    id: Value,
}

/// A tool call has ended (`done`), and its id is free again. One that failed without
/// a word (it panicked) is answered with an internal error, so that the client does
/// not wait for its answer for good; one that was cancelled is not answered.
fn ended(
    done: Result<(task::Id, ()), JoinError>,
    running: &mut HashMap<String, Call>,
) -> Option<String> {
    let (task, panicked) = match &done {
        Ok((task, ())) => (*task, false),
        Err(err) => (err.id(), err.is_panic()),
    };
    // Found by its task, not by the id of its request: a cancelled call's id may be
    // taken by a new request already.
    let name = running
        .iter()
        .find(|(_, call)| call.handle.id() == task)
        .map(|(name, _)| name.clone())?;
    let call = running.remove(&name)?;
    panicked.then(|| error_line(&call.id, INTERNAL_ERROR, "Internal error"))
}

impl Server {
    /// Reads requests from `input` and writes answers to `output` until `input` ends,
    /// or `output` cannot be written to (it is closed, or takes no line for
    /// [`WRITE_STALL`]): then nobody would hear the answers.
    pub async fn run<R, W>(self: Arc<Self>, input: R, output: W)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        // One writer: answers of calls that end at the same time stay whole lines.
        let (out, mut written) = mpsc::channel::<String>(64);
        let stall = self.stall;
        let mut writer = tokio::spawn(async move {
            let mut output = output;
            while let Some(line) = written.recv().await {
                let line = format!("{line}\n");
                let wrote = tokio::time::timeout(stall, async {
                    output.write_all(line.as_bytes()).await?;
                    output.flush().await
                })
                .await;
                if !matches!(wrote, Ok(Ok(()))) {
                    break;
                }
            }
        });
        let mut lines = LineReader::new(input, MAX_LINE);
        // The calls that run, by the id of their request.
        let mut calls: JoinSet<()> = JoinSet::new();
        let mut running: HashMap<String, Call> = HashMap::new();
        loop {
            let action = tokio::select! {
                line = lines.next(None, None) => match line {
                    Ok(Read::Line(line)) if line.trim().is_empty() => Action::Nothing,
                    Ok(Read::Line(line)) => self.dispatch(&line),
                    Ok(Read::Invalid) => {
                        Action::Reply(error_line(&Value::Null, PARSE_ERROR, "Parse error"))
                    }
                    Ok(Read::TooLong) => {
                        // Where the next message starts is unknown.
                        let line = error_line(&Value::Null, PARSE_ERROR, "Parse error: line too long");
                        let _ = out.send(line).await;
                        break;
                    }
                    // The client closed the input: the sign to end.
                    _ => break,
                },
                Some(done) = calls.join_next_with_id() => match ended(done, &mut running) {
                    Some(line) => Action::Reply(line),
                    None => Action::Nothing,
                },
                // The writer has given up: what is asked now could not be answered.
                () = out.closed() => break,
            };
            match action {
                Action::Reply(line) => {
                    if out.send(line).await.is_err() {
                        break;
                    }
                }
                Action::Call { id, params } => {
                    // What has ended meanwhile no longer counts, nor holds its id.
                    let mut heard = true;
                    while let Some(done) = calls.try_join_next_with_id() {
                        if let Some(line) = ended(done, &mut running) {
                            heard &= out.send(line).await.is_ok();
                        }
                    }
                    // The writer has given up: nobody would hear this call's answer,
                    // and it is not begun.
                    if !heard || out.is_closed() {
                        break;
                    }
                    let name = key(&id);
                    // An id names one request at a time: a second one under an id
                    // that is still at work could neither be answered apart nor
                    // cancelled apart.
                    let refused = if running.contains_key(&name) {
                        Some(error_line(
                            &id,
                            INVALID_REQUEST,
                            "Invalid Request: a request with this id is still running",
                        ))
                    } else if calls.len() >= MAX_CALLS {
                        let result = tool_result("too many tool calls at once; try again", true);
                        Some(result_line(&id, result))
                    } else {
                        None
                    };
                    if let Some(line) = refused {
                        if out.send(line).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    let (server, out) = (self.clone(), out.clone());
                    let answer_to = id.clone();
                    let handle = calls.spawn(crate::crash::scope_survivable_task(async move {
                        let line = server.call(&id, &params, &out).await;
                        let _ = out.send(line).await;
                    }));
                    running.insert(
                        name,
                        Call {
                            handle,
                            id: answer_to,
                        },
                    );
                }
                Action::Cancel(id) => {
                    // A cancelled request gets no answer.
                    if let Some(call) = running.remove(&id) {
                        call.handle.abort();
                    }
                }
                Action::Nothing => {}
            }
        }
        calls.abort_all();
        while calls.join_next().await.is_some() {}
        drop(out);
        // What is still to be written gets as long as one line does; then the writer
        // is stopped where it is.
        if tokio::time::timeout(stall, &mut writer).await.is_err() {
            writer.abort();
        }
    }

    /// What one line asks for. Everything but a tool call is answered here.
    fn dispatch(&self, line: &str) -> Action {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Action::Reply(error_line(&Value::Null, PARSE_ERROR, "Parse error"));
        };
        let invalid = |what: &str| {
            Action::Reply(error_line(
                &Value::Null,
                INVALID_REQUEST,
                &format!("Invalid Request: {what}"),
            ))
        };
        // Batches went out of the protocol; none are taken.
        let Some(message) = value.as_object() else {
            return invalid("not an object");
        };
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return invalid("not JSON-RPC 2.0");
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // An answer to a request: none was made, so there is nothing to do.
            return if message.contains_key("result") || message.contains_key("error") {
                Action::Nothing
            } else {
                invalid("no method")
            };
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = message.get("id") else {
            // A notification: never answered.
            return match (method, params.get("requestId")) {
                ("notifications/cancelled", Some(request)) => Action::Cancel(key(request)),
                _ => Action::Nothing,
            };
        };
        if !(id.is_string() || id.is_number()) {
            return invalid("the id must be a string or a number");
        }
        match method {
            "initialize" => Action::Reply(result_line(id, self.initialize(&params))),
            "ping" => Action::Reply(result_line(id, json!({}))),
            "tools/list" => Action::Reply(result_line(id, json!({ "tools": self.tools() }))),
            "tools/call" => Action::Call {
                id: id.clone(),
                params,
            },
            _ => Action::Reply(error_line(id, METHOD_NOT_FOUND, "Method not found")),
        }
    }

    /// The client's revision if it is one that is spoken here, else the newest one.
    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = VERSIONS
            .into_iter()
            .find(|version| Some(*version) == asked)
            .unwrap_or(VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "matrix-rat", "version": env!("CARGO_PKG_VERSION") },
            "instructions": format!(
                "A channel to one Matrix room, for asking a person and reading the answer. {}",
                self.caution()
            ),
        })
    }
}

/// An id of a request as a key: a number and a string that look alike stay apart.
pub(super) fn key(id: &Value) -> String {
    id.to_string()
}

pub(super) fn result_line(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

pub(super) fn error_line(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

pub(super) fn tool_result(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

#[cfg(test)]
mod tests;
