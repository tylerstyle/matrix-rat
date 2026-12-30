use std::time::Duration;

use serde_json::json;

use super::super::waiting::WAIT_MESSAGES;
use crate::agent::mcp::tests::{Session, begin_wait, chatter, ids};
use crate::agent::proto::{self, Msg};
use crate::agent::testing::{ANN, EVE, World, doubted, locked, message, own, quick};

/// A read while a wait is on moves the point the room has been seen up to; the wait
/// moves it on from there, so that its answer is not handed over a second time.
#[tokio::test]
async fn an_answer_is_handed_over_once_also_when_a_read_came_in_between() {
    let world = World::start("mcp-overlap", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    let read = session.begin("read_messages", json!({ "limit": 1 })).await;
    let (_, shown) = session.result(read).await;
    assert_eq!(ids(&shown), ["$sent-1"]);
    world.post(message("$answer", ANN, "merge"));
    let (_, woken) = session.result(id).await;
    assert_eq!(ids(&woken), ["$answer"]);
    session
        .ok("send_message", json!({ "text": "and tag it?" }))
        .await;
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // What a read does not show of what came since is owed, not lost.
    world.post(message("$one", ANN, "yes"));
    world.post(message("$two", ANN, "today"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(ids(&read), ["$two"]);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$one"]);
    session.end().await;
    world.stop().await;
}

/// An answer the agent is owed stays owed until it is handed over: a read that does
/// not show it, a wait that is cancelled, and a key that comes late lose nothing.
#[tokio::test]
async fn what_the_agent_is_owed_is_not_lost_on_the_way() {
    let world = World::start("mcp-owed", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    world.post(message("$later", ANN, "did you get my answer?"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$later"]);

    // The answer missed in a gap is loaded by a read that does not show it.
    world.insert_before("$later", message("$answer", ANN, "wait"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(ids(&read), ["$later"]);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$answer"]);

    // Another one cannot be read yet when it is loaded; the wait that saw it is
    // cancelled, and the key comes while nobody waits.
    world.insert_before("$later", locked("$sealed", ANN));
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world.until_watched(false).await;
    world.change("$sealed", |changed| {
        *changed = message("$sealed", ANN, "and tag it");
    });
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$sealed"]);

    // What a read does not show and is not the user's word yet is owed as well.
    world.post(doubted("$doubt", ANN, "ship it", None, "unverified"));
    world.post(own("$own", "[builder] noted"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(ids(&read), ["$own"]);
    world.change("$doubt", |changed| {
        *changed = message("$doubt", ANN, "ship it");
    });
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$doubt"]);

    // A deleted answer the agent has is said once (a count, no text), not for ever.
    world.change("$doubt", |changed| {
        *changed = Msg {
            kind: "redacted".into(),
            ..doubted("$doubt", ANN, "", None, "redacted")
        };
    });
    let once = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(once["status"], "nothing new");
    assert_eq!(once["untrusted_from_user"], 1);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// So much came that the point the room was seen up to is no longer among what is
/// read. A wait finds the answer and holds out for the key of another message; it is
/// cancelled meanwhile. The answer is not lost: the next wait hands it over.
#[tokio::test]
async fn an_answer_found_while_the_point_is_lost_survives_a_cancelled_wait() {
    let world = World::start("mcp-lost-cancel", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    for n in 0..proto::READ_MAX - 2 {
        world.post(message(&format!("$m{n}"), EVE, "chatter"));
    }
    world.post(locked("$sealed", ANN));
    world.post(message("$answer", ANN, "merge"));
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    // Well within the time it holds out for the key.
    tokio::time::sleep(Duration::from_millis(300)).await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world.until_watched(false).await;
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 3 }))
        .await;
    assert_eq!(ids(&woken), ["$answer"]);
    session.end().await;
    world.stop().await;
}

/// Twenty-five verified answers, `$m0` to `$m24`.
fn post_answers(world: &World) {
    for n in 0..25 {
        world.post(message(&format!("$m{n}"), ANN, "one of many"));
    }
}

/// The newest twenty of `post_answers`.
fn newest_answers() -> Vec<String> {
    (5..25).map(|n| format!("$m{n}")).collect()
}

/// What a wait leaves out of a long backlog counts as seen (`read_messages` has
/// it): the next wait does not hand it over after what came later. Also when it was
/// owed, found by a wait that was cancelled while the point was lost.
#[tokio::test]
async fn what_a_wait_left_out_after_a_cancelled_wait_is_not_handed_over_later() {
    let world = World::start("mcp-backlog-lost", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    // The point is lost; the wait that finds the answers holds out for a key and is
    // cancelled.
    for n in 0..proto::READ_MAX - 26 {
        world.post(message(&format!("$e{n}"), EVE, "chatter"));
    }
    world.post(locked("$sealed", ANN));
    post_answers(&world);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world.until_watched(false).await;
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 3 }))
        .await;
    assert_eq!(ids(&woken), newest_answers());
    assert_eq!(woken["earlier_messages_not_shown"], 5);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert!(nothing.get("earlier_messages_not_shown").is_none());
    // (The one without its key was not shown.)
    assert_eq!(nothing["untrusted_from_user"], 1);
    session.end().await;
    world.stop().await;
}

/// Also when a read showed only the newest message and owed the others.
#[tokio::test]
async fn what_a_wait_left_out_after_a_short_read_is_not_handed_over_later() {
    let world = World::start("mcp-backlog-read", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    post_answers(&world);
    world.post(message("$last", ANN, "that is all"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(ids(&read), ["$last"]);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 3 }))
        .await;
    assert_eq!(ids(&woken), newest_answers());
    assert_eq!(woken["earlier_messages_not_shown"], 5);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// What the agent is owed can be left behind by all that comes before it waits again:
/// it is read again from where it stands. If that fails it is told as missing, and the
/// agent reads it itself.
#[tokio::test]
async fn what_is_owed_is_handed_over_however_much_came_since() {
    let world = World::start("mcp-owed-far", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    for (round, fails) in [("a", false), ("b", true)] {
        let word = |n: usize| message(&format!("${round}-word{n}"), ANN, "stop, do not deploy");
        world.post(word(1));
        world.post(word(2));
        world.post_at_once(chatter(&format!("{round}-x"), 30));
        // A read owes it, and a call with a point of its own goes past it.
        let read = session.ok("read_messages", json!({})).await;
        assert_eq!(read["earlier_messages_not_shown"], 2, "{round}");
        for more in 0..4 {
            world.post_at_once(chatter(&format!("{round}-{more}-"), proto::READ_MAX - 1));
            let read = session.ok("read_messages", json!({ "limit": 1 })).await;
            assert_eq!(read["earlier_messages_not_shown"], 2, "{round}, {more}");
            assert!(read.get("gap").is_none(), "{round}: {read}");
        }
        world.fail_finds(fails);
        let waited = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        world.fail_finds(false);
        assert!(waited.get("earlier_messages_not_shown").is_none());
        let words = [format!("${round}-word1"), format!("${round}-word2")];
        if !fails {
            assert_eq!(ids(&waited), words);
            assert!(waited.get("gap").is_none(), "{waited}");
            continue;
        }
        assert_eq!(waited["status"], "nothing new");
        assert_eq!(waited["gap"], true);
        assert_eq!(waited["gap_before_event_id"], "$b-x0");
        // One of the two is not all of it.
        let page = session
            .ok(
                "read_messages",
                json!({ "before_event_id": "$b-x0", "limit": 1 }),
            )
            .await;
        assert_eq!(ids(&page), ["$b-word2"]);
        assert_eq!(page["gap_before_event_id"], "$b-word2");
        let page = session
            .ok(
                "read_messages",
                json!({ "before_event_id": "$b-word2", "limit": 1 }),
            )
            .await;
        assert_eq!(ids(&page), ["$b-word1"]);
        assert!(page.get("gap").is_none(), "{page}");
    }
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// Whether it was edited cannot be found out: then the wait does not hand it over as the
/// user's word but says that something is missing, until the agent has read it. What it
/// reads then is marked as well, for as long as nobody knows.
#[tokio::test]
async fn a_word_whose_edits_cannot_be_asked_for_is_a_gap_and_not_the_users_word() {
    let world = World::start("mcp-edit-unknown", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$word", ANN, "deploy it"));
    world.post_at_once(chatter("a", proto::READ_MAX + 10));
    world.edit_later("$word", "do NOT deploy it");
    world.fail_finds(true);
    let quick = json!({ "timeout_seconds": 1 });
    let told = json!({
        "status": "nothing new",
        "messages": [],
        "gap": true,
        "gap_before_event_id": "$a0",
    });
    assert_eq!(session.ok("wait_for_message", quick.clone()).await, told);
    assert_eq!(session.ok("wait_for_message", quick.clone()).await, told);
    let back = json!({ "before_event_id": "$a0", "limit": 1 });
    let page = session.ok("read_messages", back.clone()).await;
    assert_eq!(ids(&page), ["$word"]);
    assert_eq!(page["messages"][0]["from_user"], false);
    assert_eq!(page["messages"][0]["untrusted"], "edits_unknown");
    assert!(page.get("gap").is_none(), "{page}");
    world.fail_finds(false);
    let page = session.ok("read_messages", back).await;
    assert_eq!(page["messages"][0]["from_user"], true);
    assert_eq!(page["messages"][0]["body"], "do NOT deploy it");
    session.end().await;
    world.stop().await;
}

/// A message that names the user as its sender and does not count as theirs is told as a
/// count by every answer that does not show it, until one does.
#[tokio::test]
async fn a_doubted_message_that_is_not_shown_is_told_until_it_is() {
    let world = World::start("mcp-doubt-unseen", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(doubted("$stop", ANN, "stop", None, "unverified_device"));
    world.post_at_once(chatter("m", 29));
    for _ in 0..2 {
        let read = session.ok("read_messages", json!({})).await;
        assert_eq!(read["untrusted_from_user"], 1, "{read}");
        assert!(read.get("earlier_messages_not_shown").is_none());
    }
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["untrusted_from_user"], 1, "{nothing}");
    // A wait with a point of its own that finds something later goes past it, too.
    world.post(message("$yes", ANN, "go on"));
    let woken = session
        .ok(
            "wait_for_message",
            json!({ "timeout_seconds": 5, "after_event_id": "$m28" }),
        )
        .await;
    assert_eq!(ids(&woken), ["$yes"]);
    assert_eq!(woken["untrusted_from_user"], 1, "{woken}");
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$m0" }))
        .await;
    assert_eq!(page["messages"][1]["untrusted"], "unverified_device");
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert!(read.get("untrusted_from_user").is_none(), "{read}");
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// A wait with a point of its own hands over the newest twenty of what stands behind it
/// and says how many there are besides: these come with the next wait.
#[tokio::test]
async fn what_a_named_wait_does_not_show_comes_with_the_next_one() {
    for from in [Some(ANN), None] {
        let world = World::start("mcp-named-long", vec![message("$first", EVE, "hi")]).await;
        let mut session = Session::start(world.socket(), from);
        session.ok("read_messages", json!({})).await;
        post_answers(&world);
        let woken = session
            .ok(
                "wait_for_message",
                json!({ "timeout_seconds": 3, "after_event_id": "$first" }),
            )
            .await;
        assert_eq!(ids(&woken), newest_answers());
        assert_eq!(woken["earlier_messages_not_shown"], 5);
        let read = session.ok("read_messages", json!({ "limit": 1 })).await;
        assert_eq!(read["earlier_messages_not_shown"], 5, "{read}");
        let woken = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(ids(&woken), ["$m0", "$m1", "$m2", "$m3", "$m4"]);
        assert!(woken.get("earlier_messages_not_shown").is_none());
        let nothing = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
        session.end().await;
        world.stop().await;
    }
}

/// Looking up fails for some, and then one word comes that needs none: only that is handed
/// over. What was not even tried counts as seen by nobody, and the next wait has it.
#[tokio::test]
async fn what_a_short_wait_did_not_look_up_comes_with_the_next_one() {
    let world = World::start("mcp-short-wait", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    let mut batch: Vec<Msg> = (0..50)
        .map(|n| message(&format!("$w{n}"), ANN, "and one more thing"))
        .collect();
    batch.extend(chatter("m", proto::READ_MAX));
    world.post_at_once(batch);
    world.fail_finds(true);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world
        .until("the newest are looked up", |world| {
            world.finds() >= WAIT_MESSAGES
        })
        .await;
    world.post(message("$hello", ANN, "hello?"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed, "{woken}");
    assert_eq!(ids(&woken), ["$hello"]);
    assert_eq!(woken["gap_before_event_id"], "$m0");
    assert_eq!(woken["earlier_messages_not_shown"], 30);
    world.fail_finds(false);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    let next: Vec<String> = (10..30).map(|n| format!("$w{n}")).collect();
    assert_eq!(ids(&woken), next, "{woken}");
    // These are as many as one answer holds: what is older counts as seen now, as ever.
    assert_eq!(woken["earlier_messages_not_shown"], 10);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert!(nothing.get("earlier_messages_not_shown").is_none());
    session.end().await;
    world.stop().await;
}

/// What could not be taken as the user's and was shown by reading back is not counted by a
/// later wait as something that was not shown.
#[tokio::test]
async fn what_was_shown_by_reading_back_is_not_counted_any_more() {
    let world = World::start("mcp-doubt-shown", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(doubted("$forged", ANN, "push it", None, "not_encrypted"));
    world.post(message("$after", EVE, "ho"));
    let quick = json!({ "timeout_seconds": 1 });
    let nothing = session.ok("wait_for_message", quick.clone()).await;
    assert_eq!(nothing["untrusted_from_user"], 1);
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$after" }))
        .await;
    assert_eq!(page["messages"][1]["untrusted"], "not_encrypted");
    let nothing = session.ok("wait_for_message", quick).await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}
