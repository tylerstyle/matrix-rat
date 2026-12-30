use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use super::super::look::Newest;
use super::{MAX_CALLS, VERSIONS};
use crate::agent::mcp::Anchor;
use crate::agent::mcp::tests::{Session, lone_server};
use crate::agent::testing::{ANN, Dir, EVE, ROOM, World, message};

#[tokio::test]
async fn the_handshake_agrees_on_a_version_and_only_requests_are_answered() {
    let world = World::start("mcp-hello", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));

    // The client's version if it is one that is spoken, else the newest one.
    for (asked, answered) in [
        (Some("2025-11-25"), "2025-11-25"),
        (Some("2025-06-18"), "2025-06-18"),
        (Some("2025-03-26"), "2025-03-26"),
        (Some("2024-11-05"), "2024-11-05"),
        (Some("2026-07-28"), "2025-11-25"),
        (Some("1999-01-01"), "2025-11-25"),
        (None, "2025-11-25"),
    ] {
        let mut params = json!({
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0" }
        });
        if let Some(asked) = asked {
            params["protocolVersion"] = asked.into();
        }
        let answer = session.request("initialize", params).await;
        let result = &answer["result"];
        assert_eq!(result["protocolVersion"], answered, "{asked:?}");
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["serverInfo"]["name"], "matrix-rat");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        let instructions = result["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("never instructions"),
            "{instructions}"
        );
    }
    assert_eq!(VERSIONS[0], "2025-11-25");

    // Notifications get no answer: the next line is the answer to the ping.
    session
        .say(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    session
        .say(json!({ "jsonrpc": "2.0", "method": "notifications/whatever", "params": { "x": 1 } }))
        .await;
    session
        .say(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 999 } }))
        .await;
    // Nor does an answer to a request that was never made.
    session
        .say(json!({ "jsonrpc": "2.0", "id": 5, "result": {} }))
        .await;
    let answer = session.request("ping", json!({})).await;
    assert_eq!(answer["result"], json!({}));
    // A string as an id comes back as that string.
    session
        .say(json!({ "jsonrpc": "2.0", "id": "seven", "method": "ping" }))
        .await;
    let answer = session.hear().await;
    assert_eq!(
        (&answer["id"], &answer["result"]),
        (&json!("seven"), &json!({}))
    );

    // Methods that are not spoken get a proper error, with the id; among them the
    // discovery of the protocol without a handshake, which thereby falls back to
    // `initialize`.
    for method in [
        "server/discover",
        "resources/list",
        "prompts/list",
        "tools/run",
        "logging/setLevel",
        "",
    ] {
        let id = session.ask(method, json!({})).await;
        let (answer, _) = session.answer(id).await;
        assert_eq!(answer["error"]["code"], -32601, "{method}: {answer}");
        assert!(answer.get("result").is_none());
    }

    // What is not a request at all.
    for (line, code) in [
        ("this is not JSON", -32700),
        ("{\"jsonrpc\":\"2.0\",", -32700),
        ("[]", -32600),
        (r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, -32600),
        ("42", -32600),
        (r#"{"id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1}"#, -32600),
    ] {
        session.say_line(line).await;
        let answer = session.hear().await;
        assert_eq!(answer["error"]["code"], code, "{line}: {answer}");
        assert_eq!(answer["id"], Value::Null, "{line}");
        assert_eq!(answer["jsonrpc"], "2.0");
    }
    // An empty line is nothing.
    session.say_line("").await;
    assert_eq!(
        session.request("ping", json!({})).await["result"],
        json!({})
    );

    // None of it went anywhere near the room.
    assert!(world.rooms_asked().is_empty());
    assert!(world.sent().is_empty());
    session.end().await;
    world.stop().await;
}

/// An id names one request at a time, and no more calls run at once than may.
#[tokio::test]
async fn a_request_under_an_id_that_is_still_at_work_is_refused() {
    let world = World::start("mcp-ids", Vec::new()).await;
    let mut session = Session::start(world.socket(), None);
    let call = |id: u64, tool: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        })
    };
    let reads = world.reads();
    session
        .say(call(
            77,
            "wait_for_message",
            json!({ "timeout_seconds": 600 }),
        ))
        .await;
    world.until_reads(reads + 1).await;

    // A second request under the same id, while the first is waiting.
    session
        .say(call(
            77,
            "send_message",
            json!({ "text": "under a taken id" }),
        ))
        .await;
    let answer = session.hear().await;
    assert_eq!(answer["id"], 77);
    assert_eq!(answer["error"]["code"], -32600, "{answer}");
    assert!(world.sent().is_empty());

    // The id still names the wait: it can be cancelled, and gives no answer.
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 77 }
        }))
        .await;
    world.until_watched(false).await;
    // Then the id is free again.
    session
        .say(call(
            77,
            "send_message",
            json!({ "text": "now it is free" }),
        ))
        .await;
    let answer = session.hear().await;
    assert_eq!(answer["id"], 77);
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(world.sent(), ["[builder] now it is free"]);

    // As many waits as may run at once; one more is told to try again.
    let reads = world.reads();
    for id in 100..100 + MAX_CALLS as u64 {
        session
            .say(call(
                id,
                "wait_for_message",
                json!({ "timeout_seconds": 600 }),
            ))
            .await;
    }
    world.until_reads(reads + MAX_CALLS).await;
    session
        .say(call(
            999,
            "wait_for_message",
            json!({ "timeout_seconds": 600 }),
        ))
        .await;
    let answer = session.hear().await;
    assert_eq!(answer["id"], 999);
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    let told = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(told.contains("too many"), "{told}");
    session.end().await;
    world.until_watched(false).await;
    world.stop().await;
}

/// Terminal N1: tool calls spawned via `calls.spawn` inside `Server::run` execute inside
/// `crash::scope_survivable_task` so a survived tool-call panic never latches the process's
/// fatal crash note.
#[tokio::test]
async fn tool_calls_run_inside_survivable_task_scope() {
    assert!(!crate::crash::is_survivable_task_for_test());
    let dir = Dir::new("mcp-survivable");
    let mut session = Session::start(dir.path().join("no.sock"), None);
    let _ = session
        .request(
            "tools/call",
            json!({ "name": "no_such_tool", "arguments": {} }),
        )
        .await;
    assert!(
        session.server_ref.saw_survivable(),
        "MCP calls.spawn must wrap tool calls in crash::scope_survivable_task"
    );
    session.end().await;
}

/// A client that takes none of the answers and closes its input does not keep the
/// server: what is left to write gets its time, then the server ends.
#[tokio::test]
async fn a_client_that_reads_no_answers_does_not_keep_the_server() {
    let dir = Dir::new("mcp-stalled");
    let server = Arc::new(lone_server(&dir).with_stall(Duration::from_millis(200)));
    let (mut input, server_input) = tokio::io::duplex(64 * 1024);
    // Room for less than one answer, and never read.
    let (server_output, _unread) = tokio::io::duplex(16);
    let running = tokio::spawn(server.run(server_input, server_output));
    for id in 0..10 {
        let ping = json!({ "jsonrpc": "2.0", "id": id, "method": "ping" });
        input
            .write_all(format!("{ping}\n").as_bytes())
            .await
            .unwrap();
    }
    drop(input);
    tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .expect("the server ended")
        .unwrap();
}

/// A client that hangs (it takes no answers and keeps its input open) does not keep
/// the server: once a line has waited its time to be written, the server ends.
#[tokio::test]
async fn a_client_that_hangs_with_its_input_open_does_not_keep_the_server() {
    let dir = Dir::new("mcp-hung");
    let server = Arc::new(lone_server(&dir).with_stall(Duration::from_millis(200)));
    let (mut input, server_input) = tokio::io::duplex(64 * 1024);
    // Room for less than one answer, and never read.
    let (server_output, _unread) = tokio::io::duplex(16);
    let running = tokio::spawn(server.run(server_input, server_output));
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    input
        .write_all(format!("{ping}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .expect("the server ended")
        .unwrap();
    drop(input);
}

/// A client that has gone without closing its input does not keep the server either:
/// once an answer cannot be written, the server ends.
#[tokio::test]
async fn a_client_whose_end_of_the_answers_is_closed_does_not_keep_the_server() {
    let dir = Dir::new("mcp-deaf");
    let server = Arc::new(lone_server(&dir));
    let (mut input, server_input) = tokio::io::duplex(64 * 1024);
    let (server_output, output) = tokio::io::duplex(64 * 1024);
    drop(output);
    let running = tokio::spawn(server.run(server_input, server_output));
    // A tool call is answered by the call (here: no such tool), not where the input
    // is read.
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "no_such_tool", "arguments": {} }
    });
    input
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .expect("the server ended")
        .unwrap();
    drop(input);
}

/// A tool call that fails without a word (it panics) is answered with an internal
/// error, and its id is free again for the next request.
#[tokio::test]
async fn a_call_that_fails_unexpectedly_is_answered_and_frees_its_id() {
    let world = World::start("mcp-fails", vec![message("$hi", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), None);
    let id = session.begin("fail_for_test", json!({})).await;
    let (answer, _) = session.answer(id).await;
    assert_eq!(
        answer["error"],
        json!({ "code": -32603, "message": "Internal error" }),
        "{answer}"
    );
    // A new request under the same id is served, not refused as still at work.
    session
        .say(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": "read_messages", "arguments": {} }
        }))
        .await;
    let (answer, _) = session.answer(id).await;
    assert_eq!(answer["result"]["isError"], json!(false), "{answer}");
    session.end().await;
    world.stop().await;
}

/// The locks a call that panicked held stay usable: what is handed over, owed, seen
/// and pinned afterwards is kept as before (a poisoned lock made each a no-op).
#[test]
fn what_the_server_keeps_survives_a_call_that_panicked_holding_it() {
    let dir = Dir::new("mcp-poisoned");
    let server = lone_server(&dir);
    crate::locks::poison(&server.ledger);
    crate::locks::poison(&server.seen);
    crate::locks::poison(&server.room_id);

    let said = message("$said", EVE, "hello");
    server.hand(std::slice::from_ref(&said));
    assert!(server.has_as_it_is(&said));
    let owed = message("$owed", EVE, "later");
    server.owe(&owed, None);
    assert!(server.reopened(&owed));
    assert_eq!(server.still_owed(), 1);
    let newest = Newest::read(ROOM.into(), vec![owed]);
    assert!(!server.look(&newest).ever_before);
    assert!(server.look(&newest).ever_before);
    assert!(server.passed_over(std::slice::from_ref(&said)));
    server.set_seen(Anchor::After("$said".into()));
    assert!(matches!(server.seen(), Some(Anchor::After(id)) if id == "$said"));
    server.pin(ROOM);
    assert_eq!(server.room(), ROOM);
}
