use std::time::Duration;

use serde_json::json;

use super::super::waiting::WAIT_MESSAGES;
use super::LOOK_UPS;
use crate::agent::client::Conn;
use crate::agent::mcp::tests::{Session, begin_wait, chatter, flood, ids};
use crate::agent::proto::{self, Msg};
use crate::agent::testing::{
    ANN, EVE, OTHER_ROOM, ROOM, ROOM_NAME, World, doubted, locked, message, own, room,
};
use crate::matrix::MatrixEvent;

/// A message that is decrypted after a newer one was found is handed over in its
/// place, and the room stays seen up to the newer one: nothing is handed over twice.
#[tokio::test]
async fn a_message_decrypted_late_does_not_take_the_room_back() {
    for (name, from) in [("mcp-late-any", None), ("mcp-late-user", Some(ANN))] {
        let world = World::start(name, vec![message("$old", ANN, "earlier")]).await;
        let mut session = Session::start(world.socket(), from);
        session.ok("read_messages", json!({})).await;

        // While nobody waits: one that cannot be read yet, then one that can.
        world.post(locked("$u", ANN));
        world.post(message("$n", ANN, "second"));
        let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
        // The key comes while the wait holds out for it.
        world.change("$u", |changed| *changed = message("$u", ANN, "first"));
        let (_, woken) = session.result(id).await;
        assert_eq!(ids(&woken), ["$u", "$n"], "{name}");
        let nothing = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(
            nothing,
            json!({ "status": "nothing new", "messages": [] }),
            "{name}: handed over twice"
        );

        // The same when both come while the wait is on.
        let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
        world.post(locked("$u2", ANN));
        world.post(message("$n2", ANN, "fourth"));
        world.change("$u2", |changed| *changed = message("$u2", ANN, "third"));
        let (_, woken) = session.result(id).await;
        assert_eq!(ids(&woken), ["$u2", "$n2"], "{name}");
        let nothing = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(
            nothing,
            json!({ "status": "nothing new", "messages": [] }),
            "{name}: handed over twice"
        );

        // Asking from an earlier message on does not take it back either.
        let again = session
            .ok(
                "wait_for_message",
                json!({ "timeout_seconds": 600, "after_event_id": "$old" }),
            )
            .await;
        assert_eq!(ids(&again), ["$u", "$n", "$u2", "$n2"], "{name}");
        world.post(own("$own", "[builder] noted"));
        session.ok("read_messages", json!({ "limit": 1 })).await;
        let again = session
            .ok(
                "wait_for_message",
                json!({ "timeout_seconds": 600, "after_event_id": "$n" }),
            )
            .await;
        assert_eq!(ids(&again), ["$u2", "$n2"], "{name}");
        let nothing = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(nothing["status"], "nothing new", "{name}");
        session.end().await;
        world.stop().await;
    }
}

/// Where a message stands is not all: old messages that `serve` tells again are not
/// news, an answer that turns up later among what was seen is, and so is an answer
/// that was handed over and says something else now.
#[tokio::test]
async fn only_what_the_agent_has_not_seen_as_it_is_now_is_news() {
    let old = doubted("$old", ANN, "yes, do it", None, "unverified");
    let world = World::start("mcp-ledger", vec![message("$first", EVE, "hi"), old]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;

    // An old word of the user's is told again by `serve` (she was verified
    // meanwhile), and older messages are loaded: neither answers the question.
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.change("$old", |changed| {
        *changed = message("$old", ANN, "yes, do it");
    });
    world.insert_before("$first", message("$ancient", ANN, "go ahead"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    // What she says now does.
    world.post(message("$later", ANN, "did you get my answer?"));
    let (_, woken) = session.result(id).await;
    assert_eq!(ids(&woken), ["$later"]);

    // Her answer was missed in a gap of the sync and is loaded only now: it stands
    // before what was handed over, and was not there when the room was looked at.
    world.insert_before("$later", message("$answer", ANN, "wait"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$answer"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // She corrects the answer the agent has: told again, while it waits or before.
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.change("$answer", |changed| {
        changed.body = "merge after all".into();
        changed.edited = true;
    });
    let (_, woken) = session.result(id).await;
    assert_eq!(ids(&woken), ["$answer"]);
    assert_eq!(woken["messages"][0]["body"], "merge after all");
    world.change("$answer", |changed| changed.body = "no: wait".into());
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$answer"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // What the agent was shown as not hers is news once it is hers, wherever it
    // stands by then.
    world.post(doubted("$doubt", ANN, "tag it", None, "unverified"));
    world.post(own("$own", "[builder] noted"));
    let read = session.ok("read_messages", json!({ "limit": 2 })).await;
    assert_eq!(read["messages"][0]["from_user"], false);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.change("$doubt", |changed| {
        *changed = message("$doubt", ANN, "tag it");
    });
    let (_, woken) = session.result(id).await;
    assert_eq!(ids(&woken), ["$doubt"]);
    assert_eq!(woken["messages"][0]["from_user"], true);
    session.end().await;
    world.stop().await;
}

/// A room whose messages could not be loaded looks empty. It is not taken for an
/// empty room: what it held all along is not news when it shows later.
#[tokio::test]
async fn a_room_that_showed_nothing_does_not_make_its_history_news() {
    let world = World::start("mcp-unloaded", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    world.insert_before("$sent-1", message("$history", ANN, "go ahead"));
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    world.post(message("$answer", ANN, "wait"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$answer"]);
    session.end().await;
    world.stop().await;

    // Nor when the history shows to a read first, the question not yet among it,
    // and the read does not show all of it.
    let world = World::start("mcp-unloaded-read", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    world.unsynced("$sent-1", true);
    world.insert_before("$sent-1", message("$history-1", ANN, "go ahead"));
    world.insert_before("$sent-1", message("$history-2", ANN, "do it"));
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(ids(&read), ["$history-2"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // The same when the first thing done is to wait, or to read. (The price: in a
    // room that really is empty, what is written between such a first call and the
    // next one is not news either. Whether a room is empty or not loaded cannot be
    // told from here.)
    for first in ["wait_for_message", "read_messages"] {
        let world = World::start("mcp-unloaded-first", Vec::new()).await;
        let mut session = Session::start(world.socket(), Some(ANN));
        let arguments = match first {
            "read_messages" => json!({}),
            _ => json!({ "timeout_seconds": 1 }),
        };
        session.ok(first, arguments).await;
        world.post(message("$history", ANN, "go ahead"));
        session
            .ok("send_message", json!({ "text": "merge or wait?" }))
            .await;
        let nothing = session
            .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
            .await;
        assert_eq!(nothing["status"], "nothing new", "{first}");
        session.end().await;
        world.stop().await;
    }
    session.end().await;
    world.stop().await;
}

/// The room is the one the command line meant when `serve` was first asked:
/// whatever rooms are called later, the tools stay in it.
#[tokio::test]
async fn the_room_stays_the_one_it_was_whatever_rooms_are_called_later() {
    let world = World::start("mcp-pin", vec![message("$1", ANN, "hello")]).await;
    // Bound to the room by its name.
    let mut session = Session::start(world.socket(), None);
    assert_eq!(ids(&session.ok("read_messages", json!({})).await), ["$1"]);

    // The names change hands: the other room is now called what this one was.
    world.fake.tell(MatrixEvent::Rooms(vec![
        room(ROOM, "Renamed"),
        room(OTHER_ROOM, ROOM_NAME),
    ]));
    let renamed = async {
        loop {
            let rooms = Conn::open(&world.socket())
                .await
                .unwrap()
                .rooms()
                .await
                .unwrap();
            if rooms
                .iter()
                .any(|room| room.id == OTHER_ROOM && room.name == ROOM_NAME)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), renamed)
        .await
        .expect("serve hears of the new names");

    session
        .ok("send_message", json!({ "text": "still here" }))
        .await;
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(ids(&read), ["$1", "$sent-1"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert_eq!(world.sent(), ["[builder] still here"]);
    assert_eq!(world.rooms_asked(), [ROOM]);
    session.end().await;

    // A server whose first call is a send finds its room before it sends.
    let mut fresh = Session::start(world.socket(), None);
    let told = fresh
        .refused("send_message", json!({ "text": "to whom?" }))
        .await;
    assert!(told.contains("refused"), "{told}");
    // It meant the room that has the name now, and nothing was sent anywhere.
    assert_eq!(world.sent().len(), 1);
    assert_eq!(world.rooms_asked(), [ROOM, OTHER_ROOM]);
    fresh.end().await;
    world.stop().await;
}

/// `serve` does not tell a listener what is loaded into a gap of the sync. A wait
/// that is running reads the room again from time to time and finds it.
#[tokio::test]
async fn a_running_wait_finds_what_is_loaded_into_a_gap() {
    let world = World::start("mcp-relook", vec![message("$first", EVE, "hi")]).await;
    let mut session =
        Session::start_relooking(world.socket(), Some(ANN), Duration::from_millis(150));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    world.post(message("$later", ANN, "did you get my answer?"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$later"]);

    // The answer is loaded while a wait is running: no listener is told.
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.insert_before("$later", message("$answer", ANN, "wait"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$answer"]);

    // It is handed over once, and where the room has been seen has not moved back:
    // what came after it is not news again.
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // History that is loaded (it stands before all that is known) is not news, and
    // neither is what others say; a new message still wakes the wait once.
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.insert_before("$first", message("$ancient", ANN, "go ahead"));
    world.insert_before("$later", message("$eve-gap", EVE, "me too"));
    assert!(
        session
            .hear_within(Duration::from_millis(600))
            .await
            .is_none(),
        "woken by history or by someone else"
    );
    world.post(message("$new", ANN, "now merge"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$new"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // A wait that says itself from where takes nothing from before that point, and
    // what is loaded after it ends the wait.
    let id = begin_wait(
        &mut session,
        &world,
        json!({ "timeout_seconds": 600, "after_event_id": "$new" }),
    )
    .await;
    world.insert_before("$new", message("$gap-2", ANN, "one more thing"));
    assert!(
        session
            .hear_within(Duration::from_millis(600))
            .await
            .is_none(),
        "woken by what stands before the point the call named"
    );
    world.post(own("$own-2", "[builder] on it"));
    world.insert_before("$own-2", message("$gap-3", ANN, "and tag it"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$gap-3"]);
    // What stood before that point is not lost: a wait that names none hands it over.
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$gap-2"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
}

/// The answer is loaded behind the point the room has been seen up to (the agent's
/// own question, someone else's message came after it): it is handed over once.
#[tokio::test]
async fn an_answer_loaded_behind_the_question_is_handed_over_once() {
    let world = World::start("mcp-relook-2", vec![message("$first", EVE, "hi")]).await;
    let mut session =
        Session::start_relooking(world.socket(), Some(ANN), Duration::from_millis(150));
    session
        .ok("send_message", json!({ "text": "merge or wait?" }))
        .await;
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.post(message("$eve", EVE, "good question"));
    world.insert_before("$eve", message("$answer", ANN, "wait"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$answer"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));

    // One that cannot be read when it is loaded, behind what was handed over: when
    // its key comes it ends the wait, and the room is not taken back by it.
    world.post(message("$later", ANN, "are you there?"));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 600 }))
        .await;
    assert_eq!(ids(&woken), ["$later"]);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.insert_before("$later", locked("$sealed", ANN));
    assert!(
        session
            .hear_within(Duration::from_millis(600))
            .await
            .is_none(),
        "woken by a message nobody could read"
    );
    world.change("$sealed", |changed| {
        *changed = message("$sealed", ANN, "and tag it");
    });
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$sealed"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
}

/// A message from further back than a read reaches is told again by `serve` when it
/// changes: edited, decrypted at last, its sender verified. That is history, not the
/// user's new word: it ends no wait, and the room is not taken to be seen up to it.
#[tokio::test]
async fn an_old_message_that_changes_beyond_a_read_is_not_news() {
    let mut history = vec![
        message("$edited", ANN, "an old answer"),
        locked("$sealed", ANN),
        doubted("$doubted", ANN, "an old yes", None, "unverified_identity"),
    ];
    history.extend((0..proto::READ_MAX).map(|n| message(&format!("$m{n}"), EVE, "chatter")));
    let world = World::start("mcp-beyond", history).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.change("$edited", |changed| {
        changed.body = "an old answer, corrected".into();
        changed.edited = true;
    });
    world.change("$sealed", |changed| {
        *changed = message("$sealed", ANN, "an old secret");
    });
    world.change("$doubted", |changed| {
        *changed = message("$doubted", ANN, "an old yes");
    });
    assert!(
        session
            .hear_within(Duration::from_millis(600))
            .await
            .is_none(),
        "woken by history"
    );
    // What she says now still is news, once.
    world.post(message("$new", ANN, "the answer"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed);
    assert_eq!(ids(&woken), ["$new"]);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// The user writes while nobody waits, and then others do, more than one read holds:
/// what she wrote is handed over, once.
#[tokio::test]
async fn a_word_of_the_users_behind_more_than_one_read_is_handed_over() {
    let world = World::start("mcp-flood", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "shall I deploy?" }))
        .await;
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("m", proto::READ_MAX + 50));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$stop"]);
    assert!(woken.get("gap").is_none(), "all of it was looked at");
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    session.end().await;
    world.stop().await;
}

/// So much comes in one piece while a wait listens that `serve` tells only the end of
/// it: what was heard does not pass for all that came.
#[tokio::test]
async fn a_word_in_a_batch_that_a_listener_is_not_told_whole_is_found() {
    for (name, more) in [
        // As much as the listener is told; it may be dropped over it.
        ("mcp-batch", proto::READ_MAX),
        // Some of it is not told.
        ("mcp-batch-more", proto::READ_MAX + 20),
    ] {
        let world = World::start(name, vec![message("$first", EVE, "hi")]).await;
        let mut session =
            Session::start_relooking(world.socket(), Some(ANN), Duration::from_millis(300));
        session.ok("read_messages", json!({})).await;
        let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
        let mut batch = vec![message("$stop", ANN, "stop, do not deploy")];
        batch.extend(chatter("m", more));
        world.post_at_once(batch);
        let (failed, woken) = session.result(id).await;
        assert!(!failed, "{woken}");
        assert_eq!(ids(&woken), ["$stop"], "{name}");
        assert!(woken.get("gap").is_none(), "{name}: {woken}");
        session.end().await;
        world.stop().await;
    }
}

/// What is handed over from further back than a read reaches says what it says now: a
/// page of older messages does not hold an edit that was sent after it.
#[tokio::test]
async fn a_word_that_was_edited_since_is_handed_over_as_it_is_now() {
    // Owed by a read that did not show it, and left behind by what came since.
    let world = World::start("mcp-edit-owed", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$word", ANN, "deploy it"));
    world.post_at_once(chatter("a", 5));
    world.edit_later("$word", "do NOT deploy it");
    let read = session.ok("read_messages", json!({ "limit": 1 })).await;
    assert_eq!(read["earlier_messages_not_shown"], 1);
    world.post_at_once(chatter("b", proto::READ_MAX + 10));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$word"]);
    let word = &woken["messages"][0];
    assert_eq!(word["body"], "do NOT deploy it");
    assert_eq!(
        (&word["edited"], &word["from_user"]),
        (&json!(true), &json!(true))
    );

    // Found by the wait itself, which reads back to it.
    world.post(message("$next", ANN, "tag it"));
    world.post_at_once(chatter("c", proto::READ_MAX + 10));
    world.edit_later("$next", "do NOT tag it");
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$next"]);
    assert_eq!(woken["messages"][0]["body"], "do NOT tag it");
    // One that the agent has as it is now is no news, though a page shows it as it was.
    world.post(message("$last", ANN, "push it"));
    world.edit_later("$last", "do NOT push it");
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$last"]);
    world.post_at_once(chatter("d", proto::READ_MAX + 10));
    let looked_up = world.finds();
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    assert_eq!(world.finds(), looked_up + 1);

    // Reading back shows it as it is now, too.
    let page = session
        .ok(
            "read_messages",
            json!({ "before_event_id": "$c0", "limit": 1 }),
        )
        .await;
    assert_eq!(ids(&page), ["$next"]);
    assert_eq!(page["messages"][0]["body"], "do NOT tag it");
    assert_eq!(page["messages"][0]["from_user"], true);
    session.end().await;
    world.stop().await;
}

/// A wait that is cancelled while it still looks up what it found has handed over nothing:
/// the next one does.
#[tokio::test]
async fn a_wait_that_is_cancelled_while_it_looks_up_loses_nothing() {
    let world = World::start("mcp-look-hang", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("m", proto::READ_MAX + 10));
    world.hang_finds(true);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world
        .until("the message is looked up", |world| world.finds() > 0)
        .await;
    session
        .say(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id }
        }))
        .await;
    world.until_watched(false).await;
    world.hang_finds(false);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$stop"]);
    assert!(woken.get("gap").is_none(), "{woken}");
    session.end().await;
    world.stop().await;
}

/// Of many that came, only what is handed over is looked up, and the answer says how many
/// there are besides.
#[tokio::test]
async fn a_wait_looks_up_no_more_than_it_hands_over() {
    let world = World::start("mcp-look-ups", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post_at_once((0..30).map(|n| message(&format!("$w{n}"), ANN, "a word")));
    world.post_at_once(chatter("m", proto::READ_MAX));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    let handed = ids(&woken);
    assert_eq!((handed[0], handed[19], handed.len()), ("$w10", "$w29", 20));
    assert_eq!(woken["earlier_messages_not_shown"], 10);
    assert_eq!(world.finds(), WAIT_MESSAGES);
    // They count as seen, and reading back has them.
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, json!({ "status": "nothing new", "messages": [] }));
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$w10" }))
        .await;
    assert_eq!(ids(&page).len(), 11);
    session.end().await;
    world.stop().await;
}

/// The agent asks its first question in an empty room, and more comes than one read holds
/// before it looks again: that is what came after its question, and not what the room
/// held before.
#[tokio::test]
async fn what_comes_after_the_first_question_in_an_empty_room_is_no_history() {
    for tool in ["wait_for_message", "read_messages"] {
        for (name, behind) in [("mcp-first-near", 0), ("mcp-first-far", 60)] {
            let world = World::start(name, Vec::new()).await;
            let mut session = Session::start(world.socket(), Some(ANN));
            session
                .ok("send_message", json!({ "text": "shall I deploy?" }))
                .await;
            world.post_at_once(chatter("a", 60 - behind));
            world.post(message("$no", ANN, "no"));
            world.post_at_once(chatter("b", 60 + behind));
            if tool == "read_messages" {
                let read = session.ok(tool, json!({})).await;
                assert_eq!(read["earlier_messages_not_shown"], 1, "{name}: {read}");
                assert!(read.get("gap").is_none(), "{name}: {read}");
            }
            let woken = session
                .ok("wait_for_message", json!({ "timeout_seconds": 2 }))
                .await;
            assert_eq!(ids(&woken), ["$no"], "{tool}, {name}: {woken}");
            assert!(woken.get("gap").is_none(), "{tool}, {name}: {woken}");
            session.end().await;
            world.stop().await;
        }
    }
    // More than a look reads in all: what was not looked at is told.
    let world = World::start("mcp-first-flood", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "shall I deploy?" }))
        .await;
    world.post(message("$no", ANN, "no"));
    world.post_at_once(flood("m"));
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 4 }))
        .await;
    assert_eq!(nothing["gap"], true, "{nothing}");
    assert_eq!(nothing["gap_before_event_id"], "$m1");
    session.end().await;
    world.stop().await;
}

/// The same, and older messages cannot be had: whether what is there came before the
/// question or after it is not known. It is not handed over as news, and the wait says that
/// something is missing; what comes meanwhile is told, and all of it is found later.
#[tokio::test]
async fn what_came_after_the_first_question_is_told_as_missing_while_nobody_knows_it() {
    let world = World::start("mcp-first-unsure", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "shall I deploy?" }))
        .await;
    world.fail_pages(true);
    world.post(message("$no", ANN, "no"));
    world.post_at_once(chatter("m", 60));
    world.post(message("$later", ANN, "ask me again tomorrow"));
    world.post_at_once(chatter("n", 60));
    let quiet = json!({ "status": "nothing new", "messages": [], "gap": true });
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, quiet);
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.post(message("$hello", ANN, "are you there?"));
    let (failed, woken) = session.result(id).await;
    assert!(!failed, "{woken}");
    assert_eq!((ids(&woken), &woken["gap"]), (vec!["$hello"], &json!(true)));
    world.fail_pages(false);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$no", "$later"], "{woken}");
    assert!(woken.get("gap").is_none(), "{woken}");
    session.end().await;
    world.stop().await;

    // A read shows what it is asked for, and what stands before that is a gap.
    let world = World::start("mcp-first-unsure-read", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session
        .ok("send_message", json!({ "text": "shall I deploy?" }))
        .await;
    world.fail_pages(true);
    world.post(message("$no", ANN, "no"));
    world.post_at_once(chatter("m", 120));
    let read = session.ok("read_messages", json!({ "limit": 5 })).await;
    assert_eq!(ids(&read), ["$m115", "$m116", "$m117", "$m118", "$m119"]);
    assert_eq!(read["gap_before_event_id"], "$m115");
    world.fail_pages(false);
    let page = session
        .ok(
            "read_messages",
            json!({ "before_event_id": "$m115", "limit": 100 }),
        )
        .await;
    assert_eq!(page["gap_before_event_id"], "$m15");
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$m15" }))
        .await;
    assert_eq!(ids(&page)[..2], ["$sent-1", "$no"]);
    assert!(page.get("gap").is_none(), "{page}");
    session.end().await;
    world.stop().await;
}

/// A message that turned up late, among what was seen long ago, is found by the look that
/// reads back to it, too.
#[tokio::test]
async fn a_late_message_among_known_ones_is_found_by_reading_back() {
    let history = vec![message("$one", EVE, "hi"), message("$two", EVE, "ho")];
    let world = World::start("mcp-late-far", history).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.insert_before("$two", message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("m", proto::READ_MAX + 10));
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 2 }))
        .await;
    assert_eq!(ids(&woken), ["$stop"], "{woken}");
    session.end().await;
    world.stop().await;
}

/// The first thing an empty room shows is someone else's, and then more comes than a
/// listener is told: that is no first look at the room, and nothing of it is history.
#[tokio::test]
async fn a_word_after_the_first_that_an_empty_room_ever_showed_is_found() {
    let world = World::start("mcp-gap-empty", Vec::new()).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    let id = begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world.post(message("$first", EVE, "hi"));
    let mut batch = vec![message("$stop", ANN, "stop, do not deploy")];
    batch.extend(chatter("m", proto::READ_MAX + 20));
    world.post_at_once(batch);
    let (failed, woken) = session.result(id).await;
    assert!(!failed, "{woken}");
    assert_eq!(ids(&woken), ["$stop"]);
    session.end().await;
    world.stop().await;
}

/// Older messages cannot be had: what one read holds is all there is, and the answer
/// says that something is missing.
#[tokio::test]
async fn a_look_that_cannot_read_back_says_so() {
    let world = World::start("mcp-gap-fail", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.post_at_once(chatter("m", proto::READ_MAX));
    world.fail_pages(true);
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing["status"], "nothing new");
    assert_eq!(nothing["gap"], true);
    assert_eq!(nothing["gap_before_event_id"], "$m0");
    let told = session
        .refused("read_messages", json!({ "before_event_id": "$m0" }))
        .await;
    assert!(told.contains("could not load"), "{told}");
    world.fail_pages(false);
    let page = session
        .ok("read_messages", json!({ "before_event_id": "$m0" }))
        .await;
    assert_eq!(ids(&page), ["$first", "$stop"]);
    assert!(page.get("gap").is_none(), "{page}");
    session.end().await;
    world.stop().await;
}

/// A room that shows nothing though it did before could not be loaded: that is not
/// told as a room where nothing came, and what it holds is found when it shows again.
#[tokio::test]
async fn a_room_that_shows_nothing_any_more_is_not_told_as_quiet() {
    let world = World::start("mcp-gap-blank", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    world.post(message("$stop", ANN, "stop, do not deploy"));
    world.blank(true);
    let quiet = json!({ "status": "nothing new", "messages": [], "gap": true });
    let nothing = session
        .ok("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(nothing, quiet);
    let read = session.ok("read_messages", json!({})).await;
    assert_eq!(read, json!({ "messages": [], "gap": true }));
    world.blank(false);
    let woken = session
        .ok("wait_for_message", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(ids(&woken), ["$stop"]);
    assert!(woken.get("gap").is_none(), "{woken}");
    session.end().await;
    world.stop().await;
}

/// If the time does not suffice for all, it is the newest words that are looked up.
#[tokio::test]
async fn the_newest_words_are_looked_up_first() {
    let world = World::start("mcp-newest-first", vec![message("$first", EVE, "hi")]).await;
    let mut session = Session::start(world.socket(), Some(ANN));
    session.ok("read_messages", json!({})).await;
    let mut batch: Vec<Msg> = (0..WAIT_MESSAGES)
        .map(|n| message(&format!("$w{n}"), ANN, "and one more thing"))
        .collect();
    batch.extend(chatter("m", proto::READ_MAX));
    world.post_at_once(batch);
    world.hang_finds(true);
    begin_wait(&mut session, &world, json!({ "timeout_seconds": 600 })).await;
    world
        .until("the first are looked up", |world| world.finds() >= LOOK_UPS)
        .await;
    let mut first = world.found();
    first.sort();
    assert_eq!(first, ["$w16", "$w17", "$w18", "$w19"]);
    session.end().await;
    world.stop().await;
}
