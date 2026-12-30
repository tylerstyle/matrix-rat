use std::time::Duration;

use serde_json::{Value, json};

use super::super::look::{CATCH_UP_PAGES, Newest};
use super::GAPS_MAX;
use crate::agent::mcp::tests::{Session, begin_wait, chatter, flood, ids, lone_server};
use crate::agent::proto::{self, Msg};
use crate::agent::testing::{ANN, Dir, EVE, ROOM, World, message, quick};

/// More came than a look reads: every answer says so, until the agent has read back
/// from the message that is named, page by page, to what was seen before.
#[tokio::test]
async fn a_part_of_the_room_that_no_look_reached_is_told_until_it_is_read() {
    let world = World::start("mcp-gap", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("far", proto::READ_MAX));
    world.post_at_once(flood("m"));
    let quick = json!({ "timeout_seconds": 1 });
    let told = json!({
        "status": "nothing new",
        "messages": [],
        "gap": true,
        "gap_before_event_id": "$m1",
    });
    // (Long enough for all that it reads, on a busy machine as well.)
    let first = json!({ "timeout_seconds": 4 });
    assert_eq!(session.ok("wait_for_message", first).await, told);
    assert_eq!(world.pages(), CATCH_UP_PAGES);
    // The next one still does, though it reads nothing it does not know.
    assert_eq!(session.ok("wait_for_message", quick.clone()).await, told);
    assert_eq!(world.pages(), CATCH_UP_PAGES);
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(read["gap"], true);
    assert_eq!(read["gap_before_event_id"], "$m1");
    // Pages that do not reach it change nothing.
    let near = session
        .ok("read_messages", json!({ "before_event_id": "$m200" }))
        .await;
    assert_eq!(near["gap_before_event_id"], "$m1");

    let page = session
        .ok(
            "read_messages",
            json!({ "before_event_id": "$m1", "limit": 100 }),
        )
        .await;
    assert_eq!(ids(&page).len(), 100);
    assert_eq!(ids(&page)[0], "$far1");
    assert_eq!(page["gap"], true);
    assert_eq!(page["gap_before_event_id"], "$far1");
    // From then on it is told as what is left of it.
    let nothing = session.ok("wait_for_message", quick.clone()).await;
    assert_eq!(nothing["gap"], true);
    assert_eq!(nothing["gap_before_event_id"], "$far1");
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$far1" }))
        .await;
    assert_eq!(ids(&page), ["$first", "$stop", "$far0"]);
    assert_eq!(page["messages"][1]["from_user"], true);
    assert!(page.get("gap").is_none(), "{page}");
    let nothing = session.ok("wait_for_message", quick).await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// A page can reach over the place: the agent reads back from the oldest message it
/// was shown, and not from the one that is named.
#[tokio::test]
async fn a_page_that_reaches_over_the_gap_closes_it() {
    let world = World::start("mcp-gap-over", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(flood("m"));
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(read["gap_before_event_id"], "$m1");
    let page = session
        .ok(
            "read_messages",
            json!({ "before_event_id": "$m50", "limit": 100 }),
        )
        .await;
    assert_eq!(ids(&page)[..2], ["$first", "$stop"]);
    assert!(page.get("gap").is_none(), "{page}");
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// Two such places, the first of them never read: both are told, one after the other.
#[tokio::test]
async fn a_second_gap_does_not_hide_the_first() {
    let world = World::start("mcp-gap-two", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post_at_once(flood("a"));
    session.ok("read_messages", json!({})).await;
    world.post_at_once(flood("b"));
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(read["gap_before_event_id"], "$b1");
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$b1" }))
        .await;
    assert_eq!(page["gap_before_event_id"], "$a1");
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$a1" }))
        .await;
    assert_eq!(ids(&page), ["$first", "$a0"]);
    assert!(page.get("gap").is_none(), "{page}");
    session.end().await;
    world.stop().await;
}

/// The place is found by the first part of a wait. Its later parts read what is known
/// by then, and the wait says it all the same; so does the next one if this one is
/// cancelled.
#[tokio::test]
async fn a_gap_is_told_whichever_part_of_a_wait_found_it() {
    let world = World::start("mcp-gap-parts", vec![message("$first", EVE, "hi")]).await;
    let mut session =
        Session::start_relooking(world.socket(), Some(ANN), Duration::from_millis(100));
    session.ok("read_messages", json!({})).await;
    world.post_at_once(flood("m"));
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    // Later parts have looked at the room, too.
    world.until_reads(world.reads() + 3).await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world.until_watched(false).await;
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert_eq!(nothing["gap"], true);
    assert_eq!(nothing["gap_before_event_id"], "$m1");
    // It stands beside what a wait finds as well.
    world.post(message("$yes", ANN, "go on"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$yes"]);
    assert_eq!(woken["gap"], true);
    session.end().await;
    world.stop().await;
}

/// What a room held before the agent looked at it for the first time is no gap, and
/// neither is what comes in a busy room of which every part is looked at.
#[tokio::test]
async fn a_first_look_and_a_busy_room_have_no_gap() {
    for first in ["read_messages", "wait_for_message", "send_message"] {
        let mut history = vec![message("$old", ANN, "an old stop")];
        history.extend(flood("h"));
        let world = World::start("mcp-gap-none", history).await;
        let mut session = Session::start(world.socket(), Some(ANN));
        let arguments = match first {
            "read_messages" => json!({}),
            "send_message" => json!({ "text": "shall I deploy?" }),
            _ => json!({ "timeout_seconds": 1 }),
        };
        let answer = session.ok(first, arguments).await;
        assert!(answer.get("gap").is_none(), "{first}: {answer}");
        for round in 0..3 {
            // The point the room was seen up to is long gone from what is read, and
            // what is read still begins with something known. (What the agent has sent
            // came since the first look, too.)
            world.post_at_once(chatter(&format!("r{round}-"), proto::READ_MAX - 2));
            let nothing = session
                .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
                .await;
            assert_eq!(
                nothing,
                json!({ "status": "nothing new", "messages": [] }),
                "{first}, {round}"
            );
        }
        assert_eq!(world.pages(), 0, "{first}: read back without a reason");
        session.end().await;
        world.stop().await;
    }
}

/// So much stands in a room that is no message (reactions, edits, who joined) that a page
/// of older messages holds none: that is not the room's beginning. The gap stays, and
/// ends further back each time, until it is read.
#[tokio::test]
async fn a_page_without_a_message_does_not_close_a_gap() {
    let world = World::start("mcp-gap-quiet", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("m", proto::READ_MAX));
    world.quiet_before("$m0", 2 + CATCH_UP_PAGES);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 4 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert_eq!(nothing["gap"], true, "{nothing}");
    // As a client that goes by the answers reads back.
    let mut answer = nothing;
    let mut read = Vec::new();
    let mut empty = 0;
    for _ in 0..10 {
        if answer.get("gap").is_none() {
            break;
        }
        let before = answer["gap_before_event_id"].clone();
        answer = session
            .ok("read_messages", json!({ "before_event_id": before }))
            .await;
        read.extend(ids(&answer).into_iter().map(str::to_owned));
        if ids(&answer).is_empty() {
            empty += 1;
            // Every other answer goes on telling it as well, from where that page got to.
            let latest = session.ok("read_messages", json!({ "limit": 1 })).await;
            assert_eq!(latest["gap"], true, "{latest}");
            assert_eq!(latest["gap_before_event_id"], answer["gap_before_event_id"]);
        }
    }
    assert!(empty > 0, "every page held a message");
    assert_eq!(read, ["$first", "$stop"]);
    assert!(answer.get("gap").is_none(), "{answer}");
    session.end().await;
    world.stop().await;
}

/// A page that is asked for twice, because its first answer got lost, says again that
/// there is more; and so does every other answer until all of it was read.
#[tokio::test]
async fn a_page_that_is_read_twice_leaves_its_gap_open() {
    let world = World::start("mcp-gap-twice", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("far", 40));
    world.post_at_once(flood("m"));
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(read["gap_before_event_id"], "$m1");
    for limit in [20, 20, 10] {
        let page = session
            .ok(
                "read_messages",
                json!({ "before_event_id": "$m1", "limit": limit }),
            )
            .await;
        assert_eq!(page["gap"], true, "{limit}: {page}");
        assert_eq!(page["gap_before_event_id"], "$far21", "{limit}");
    }
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["gap_before_event_id"], "$far21");
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(read["gap_before_event_id"], "$far21");
    session.end().await;
    world.stop().await;
}

/// Reads back through every gap that `answer` and those after it name, `limit` messages at
/// a time, as an agent does that goes by the answers. Returns what it was shown.
async fn read_all_gaps(session: &mut Session, answer: Value, limit: usize) -> Vec<String> {
    let mut answer = answer;
    let mut shown = Vec::new();
    for _ in 0..300 {
        if answer.get("gap").is_none() {
            return shown;
        }
        let before = answer["gap_before_event_id"].clone();
        answer = session
            .ok(
                "read_messages",
                json!({ "before_event_id": before, "limit": limit }),
            )
            .await;
        shown.extend(ids(&answer).into_iter().map(str::to_owned));
    }
    panic!("there is no end of gaps: {answer}");
}

/// So many words of the user's cannot be looked up that no more gaps can be noted: the rest
/// stays owed. The agent has every one of them in the end.
#[tokio::test]
async fn what_finds_no_room_among_the_gaps_stays_owed() {
    let world = World::start("mcp-gaps-owed", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    let words: Vec<String> = (0..40).map(|n| format!("$w{n}")).collect();
    let mut batch = Vec::new();
    for (n, word) in words.iter().enumerate() {
        batch.push(message(word, ANN, "and one more thing"));
        batch.extend(chatter(&format!("c{n}-"), 10));
    }
    batch.extend(chatter("m", proto::READ_MAX));
    world.post_at_once(batch);
    world.fail_finds(true);
    let mut answer = Value::Null;
    for _ in 0..2 {
        answer = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(answer["status"], "nothing new");
        assert_eq!(answer["gap"], true);
    }
    // (Some are a gap each, and the others are counted.)
    assert_eq!(
        answer["earlier_messages_not_shown"],
        words.len() - GAPS_MAX,
        "{answer}"
    );
    let mut had = read_all_gaps(&mut session, answer, 1).await;
    world.fail_finds(false);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    had.extend(ids(&woken).into_iter().map(str::to_owned));
    for word in &words {
        assert!(had.contains(word), "{word} is missing: {had:?}");
    }
    session.end().await;
    world.stop().await;
}

/// So often more came than a look could reach that no more gaps can be noted: two become one
/// that spans both, and nothing in either is passed over.
#[tokio::test]
async fn a_look_that_finds_no_room_for_a_gap_loses_none() {
    let world = World::start("mcp-gaps-many", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.fail_pages(true);
    let words: Vec<String> = (0..GAPS_MAX + 3).map(|n| format!("$w{n}")).collect();
    let mut answer = Value::Null;
    for (n, word) in words.iter().enumerate() {
        world.post(message(word, ANN, "and one more thing"));
        world.post_at_once(chatter(&format!("c{n}-"), proto::READ_MAX));
        answer = session.ok("read_messages", json!({ "limit": 1 })).await;
        assert_eq!(answer["gap_before_event_id"], format!("$c{n}-0"));
    }
    world.fail_pages(false);
    let had = read_all_gaps(&mut session, answer, proto::READ_MAX).await;
    for word in &words {
        assert!(had.contains(word), "{word} is missing");
    }
    session.end().await;
    world.stop().await;
}

/// A look at the room that reaches over the one half of a joined gap has not read the
/// other: the gap stays.
#[test]
fn a_look_over_one_half_of_a_joined_gap_leaves_it_open() {
    let dir = Dir::new("mcp-joined");
    let server = lone_server(&dir);
    let read = |messages: Vec<Msg>| Newest::read(ROOM.to_owned(), messages);
    server.look(&read(chatter("start", 3)));
    for n in 0..=GAPS_MAX {
        server.look(&read(chatter(&format!("c{n}-"), 3)));
    }
    let named = || {
        let mut answer = json!({});
        server.tell_gap(&mut answer, None, false);
        answer["gap_before_event_id"].clone()
    };
    let last = format!("$c{GAPS_MAX}-0");
    assert_eq!(named(), last);
    // What came between the last two looks, as a look that reads further back has it.
    let mut both = chatter(&format!("c{}-", GAPS_MAX - 1), 3);
    both.push(message("$word", ANN, "stop"));
    both.extend(chatter(&format!("c{GAPS_MAX}-"), 3));
    server.look(&read(both));
    assert_eq!(named(), last);
}

/// So much was looked at since a gap opened that nothing from before it is remembered: it
/// still ends where the room had been seen up to, and not at the room's beginning.
#[tokio::test]
async fn a_gap_ends_where_it_began_however_much_came_since() {
    let world = World::start("mcp-gap-far", chatter("h", 300)).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(flood("m"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(read["gap_before_event_id"], "$m1");
    for n in 0..8 {
        world.post_at_once(chatter(&format!("c{n}-"), 550));
        session.ok("read_messages", json!({ "limit": 1 })).await;
    }
    let page = session
        .ok(
            "read_messages",
            json!({ "before_event_id": "$m1", "limit": 10 }),
        )
        .await;
    assert!(ids(&page).contains(&"$stop"));
    assert!(ids(&page).contains(&"$h299"));
    assert!(page.get("gap").is_none(), "{page}");
    session.end().await;
    world.stop().await;
}

/// The server has let go of the event that a gap ends before: nobody can read on from it.
/// That is told once, and then the gap stands in nobody's way. A page that fails for another
/// reason leaves it as it is.
#[tokio::test]
async fn a_gap_whose_end_is_gone_is_told_once_and_makes_way() {
    let world = World::start("mcp-gap-gone", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    for part in ["a", "b"] {
        world.post(message(&format!("$stop-{part}"), ANN, "stop"));
        world.post_at_once(flood(part));
        let read = session.ok("read_messages", json!({ "limit": 1 })).await;
        assert_eq!(read["gap_before_event_id"], format!("${part}1"));
    }
    let latest = json!({ "limit": 1 });
    let newer = json!({ "before_event_id": "$b1" });
    world.fail_pages(true);
    let told = session.refused("read_messages", newer.clone()).await;
    assert!(!told.contains("cannot be read any more"), "{told}");
    world.fail_pages(false);
    let read = session.ok("read_messages", latest.clone()).await;
    assert_eq!(read["gap_before_event_id"], "$b1");

    world.remove("$b1");
    let told = session.refused("read_messages", newer.clone()).await;
    assert!(told.contains("no such message"), "{told}");
    assert!(told.contains("cannot be read any more"), "{told}");
    let read = session.ok("read_messages", latest).await;
    assert_eq!(read["gap_before_event_id"], "$a1");
    // It is not said again, nor of a message that no gap ends before.
    let told = session.refused("read_messages", newer).await;
    assert!(!told.contains("cannot be read any more"), "{told}");
    session.end().await;
    world.stop().await;
}
