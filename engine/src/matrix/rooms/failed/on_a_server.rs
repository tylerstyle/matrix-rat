//! A send fails for real on the dev homeserver, the same way every time: by permission. Bob makes a room,
//! invites alice (the worker) and raises the level needed to send anything (`events_default`) to 50
//! whenever alice is to fail.

use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
use matrix_sdk::ruma::events::room::power_levels::RoomPowerLevelsEventContent;
use matrix_sdk::ruma::events::{EmptyStateKey, InitialStateEvent, TimelineEventType};
use serde_json::Value;

use super::*;
use crate::matrix::chaos::{Fault, Proxy, Rule};
use crate::matrix::testing::spawn_that_asks_for_older;
use crate::matrix::{MatrixEventRx, MatrixHandle};
use crate::paths::Paths;

mod votes;

fn homeserver() -> String {
    let named = std::env::var("MATRIX_RAT_TEST_HOMESERVER");
    named.unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned())
}

/// What `work` gives. Every wait has this limit: a server that does not answer, or a worker that does not
/// end, must not hold up all the tests after this one.
async fn in_time<T>(what: &str, work: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(60);
    let done = tokio::time::timeout(limit, work).await;
    done.unwrap_or_else(|_| panic!("not within {} s: {what}", limit.as_secs()))
}

struct Bob {
    client: matrix_sdk::Client,
    room: matrix_sdk::Room,
    sync: tokio::task::JoinHandle<()>,
}

impl Bob {
    /// He makes a room called `name`, and invites alice.
    async fn with_a_room(name: String) -> Self {
        Self::with_a_room_that_is(name, false).await
    }

    async fn with_a_room_that_is(name: String, encrypted: bool) -> Self {
        in_time("bob makes a room", Self::makes_a_room(name, encrypted)).await
    }

    async fn makes_a_room(name: String, encrypted: bool) -> Self {
        let bob = matrix_sdk::Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await
            .unwrap();
        bob.matrix_auth()
            .login_username("bob", "bobpass")
            .initial_device_display_name("matrix-rat failed changes test")
            .send()
            .await
            .unwrap();
        bob.sync_once(SyncSettings::default()).await.unwrap();
        let mut create = CreateRoom::new();
        create.invite = vec!["@alice:localhost".try_into().unwrap()];
        create.name = Some(name);
        if encrypted {
            let encryption = RoomEncryptionEventContent::with_recommended_defaults();
            let encryption = InitialStateEvent::new(EmptyStateKey, encryption);
            create.initial_state = vec![encryption.to_raw_any()];
        }
        let room = bob.create_room(create).await.expect("create room");
        // Bob's client knows the room's state from the sync.
        let sync = tokio::spawn({
            let bob = bob.clone();
            async move {
                let _ = bob.sync(SyncSettings::default()).await;
            }
        });
        Self {
            client: bob,
            room,
            sync,
        }
    }

    /// Sending anything at all takes this level.
    async fn sets_level(&self, level: i64) {
        let known = async {
            loop {
                if let Ok(levels) = self.room.power_levels().await {
                    return levels;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let mut levels = in_time("bob knows the room's power levels", known).await;
        levels.events_default = level.try_into().unwrap();
        for kind in [
            TimelineEventType::RoomMessage,
            TimelineEventType::Reaction,
            TimelineEventType::RoomRedaction,
        ] {
            levels.events.remove(&kind);
        }
        // Room v12+ forbids listing privileged creators in `users`.
        if let Some(creators) = &levels.rules.privileged_creators {
            for creator in creators.clone() {
                levels.users.remove(&creator);
            }
        }
        let content = RoomPowerLevelsEventContent::try_from(levels).unwrap();
        let sent = in_time("bob sets a level", async {
            self.room.send_state_event(content).await
        });
        sent.await.unwrap();
    }

    /// What his server gives him of the room's latest events, as JSON. What he has no key for is one that
    /// is encrypted.
    async fn sees(&self) -> Vec<Value> {
        let options = matrix_sdk::room::MessagesOptions::backward();
        let page = self.room.messages(options).await.unwrap();
        page.chunk
            .iter()
            .filter_map(|event| serde_json::from_str::<Value>(event.raw().json().get()).ok())
            .collect()
    }

    /// The same, once `ready` accepts it.
    async fn sees_soon(&self, what: &str, ready: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let looks = async {
            loop {
                let seen = self.sees().await;
                if ready(&seen) {
                    return seen;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        };
        in_time(&format!("bob sees {what}"), looks).await
    }

    async fn end(self) {
        self.sync.abort();
        let leaves = async {
            let _ = self.room.leave().await;
            let _ = self.client.matrix_auth().logout().await;
        };
        in_time("bob leaves", leaves).await;
    }
}

/// The worker, in bob's room, which is open.
struct Alice {
    room_id: String,
    handle: MatrixHandle,
    events: MatrixEventRx,
    root: std::path::PathBuf,
}

impl Alice {
    /// `homeserver`: where she finds it. `tag`: for her folder.
    async fn in_the_room_of(bob: &Bob, homeserver: String, tag: &str) -> Self {
        let room_id = bob.room.room_id().to_string();
        let name = format!("matrix-rat-{tag}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&root);
        let paths = paths_in(&root);
        paths.create_dirs().unwrap();
        let (handle, events) = spawn_that_asks_for_older(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username: "alice".to_owned(),
            password: "alicepass".to_owned().into(),
        });
        let mut alice = Self {
            room_id,
            handle,
            events,
            root,
        };
        alice.lists_it("the invitation arrives", |_| true).await;
        alice.handle.send(MatrixCmd::Join {
            room_id: alice.room_id.clone(),
        });
        // An invitation has no timeline to open: joined first.
        let is_joined = |room: &crate::matrix::RoomSummary| !room.is_pending();
        alice.lists_it("alice joins", is_joined).await;
        alice.handle.send(MatrixCmd::OpenRoom {
            room_id: alice.room_id.clone(),
            generation: 1,
        });
        alice
    }

    async fn lists_it(&mut self, what: &str, ready: impl Fn(&crate::matrix::RoomSummary) -> bool) {
        let listed = async {
            loop {
                match self.events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err)
                    | MatrixEvent::ActionFailed(err)
                    | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms)
                        if rooms.iter().any(|r| r.id == self.room_id && ready(r)) =>
                    {
                        return;
                    }
                    _ => {}
                }
            }
        };
        in_time(what, listed).await;
    }

    /// Her timeline once `ready` accepts it.
    async fn until(&mut self, what: &str, ready: impl Fn(&[Message]) -> bool) -> Vec<Message> {
        let shown = async {
            loop {
                match self.events.recv().await.expect("worker stopped") {
                    MatrixEvent::ActionFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Timeline {
                        room_id, messages, ..
                    } if room_id == self.room_id && ready(&messages) => break messages,
                    _ => {}
                }
            }
        };
        in_time(what, shown).await
    }

    fn sends(&self, text: &str) {
        self.handle.send(MatrixCmd::Send {
            send: 0,
            room_id: self.room_id.clone(),
            message: text_of(text),
            reply_to: None,
        });
    }

    fn edits(&self, item: ItemRef, text: &str) {
        self.handle.send(MatrixCmd::Edit {
            send: 0,
            room_id: self.room_id.clone(),
            item,
            message: text_of(text),
        });
    }

    /// Her last change waits beside the send queue.
    async fn hears_that_it_is_noted(&mut self) {
        let heard = async {
            loop {
                match self.events.recv().await.expect("worker stopped") {
                    MatrixEvent::EditNoted(_) => return,
                    MatrixEvent::EditQueued(_) => panic!("its message was not on its way any more"),
                    MatrixEvent::EditNotSent { reason, .. } => panic!("{reason}"),
                    _ => {}
                }
            }
        };
        in_time("it is said that the change waits", heard).await;
    }

    async fn end(mut self) {
        self.handle.send(MatrixCmd::Shutdown);
        let ends = async { while self.events.recv().await.is_some() {} };
        in_time("the worker ends", ends).await;
        let _ = std::fs::remove_dir_all(self.root);
    }
}

fn paths_in(root: &std::path::Path) -> Paths {
    Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    }
}

fn logs() {
    let level = std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(level)
        .with_test_writer()
        .try_init();
}

/// Whether one of the events `seen` by bob says `body`.
fn says(seen: &[Value], body: &str) -> bool {
    seen.iter().any(|event| event["content"]["body"] == body)
}

/// What the server calls her message that says `body`, once it has it.
fn on_server(messages: &[Message], body: &str) -> Option<ItemRef> {
    let is_it = |m: &&Message| m.body == body && matches!(m.item, Some(ItemRef::Event(_)));
    messages.iter().find(is_it)?.item.clone()
}

/// 1. Alice's edit is refused and her next message waits; with the level back down,
///    `Retry` sends both, and bob sees the edit.
/// 2. Her reaction is refused; `Discard` takes it back, and bob never sees it.
/// 3. Her deletion of her message is refused; `Discard` keeps the message, with its
///    text (`abort_send` of a deletion of an event on the server puts the content
///    back), and bob still sees it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn failed_changes_can_be_retried_or_discarded() {
    logs();
    let pid = std::process::id();
    let bob = Bob::with_a_room(format!("failed changes {pid}")).await;
    let mut alice = Alice::in_the_room_of(&bob, homeserver(), "failed").await;

    // Alice's message, on the server.
    let original = format!("original {pid}");
    alice.sends(&original);
    let messages = alice
        .until("the message is sent", |messages: &[Message]| {
            on_server(messages, &original).is_some()
        })
        .await;
    let mine = on_server(&messages, &original).unwrap();
    let ItemRef::Event(mine_id) = mine.clone() else {
        unreachable!()
    };
    let is_mine = |m: &&Message| m.item.as_ref() == Some(&mine);

    // 1. An edit refused, a message held up, both sent by `Retry`.
    bob.sets_level(50).await;
    let edited = format!("edited {pid}");
    alice.edits(mine.clone(), &edited);
    alice
        .until("the edit fails", |messages: &[Message]| {
            messages
                .iter()
                .find(is_mine)
                .is_some_and(|m| m.edit_error.as_deref() == Some("not allowed in this room"))
        })
        .await;
    let after_edit = format!("after the edit {pid}");
    alice.sends(&after_edit);
    alice
        .until("the message waits", |messages: &[Message]| {
            messages
                .iter()
                .any(|m| m.body == after_edit && m.held && m.state == SendState::Sending)
        })
        .await;
    bob.sets_level(0).await;
    alice.handle.send(MatrixCmd::Retry {
        room_id: alice.room_id.clone(),
        item: mine.clone(),
    });
    alice
        .until("both go out", |messages: &[Message]| {
            messages
                .iter()
                .find(is_mine)
                .is_some_and(|m| m.edit_error.is_none() && m.body == edited)
                && messages
                    .iter()
                    .any(|m| m.body == after_edit && m.state == SendState::Sent && !m.held)
        })
        .await;
    bob.sees_soon("the edit and the message after it", |seen| {
        let edit = |event: &Value| event["content"]["m.new_content"]["body"] == edited.as_str();
        seen.iter().any(edit) && says(seen, &after_edit)
    })
    .await;

    // 2. A reaction refused, discarded: bob never sees it.
    bob.sets_level(50).await;
    alice.handle.send(MatrixCmd::ToggleReaction {
        room_id: alice.room_id.clone(),
        item: mine.clone(),
        key: "👍".to_owned(),
        shortcode: None,
    });
    alice
        .until("the reaction fails", |messages: &[Message]| {
            messages
                .iter()
                .find(is_mine)
                .is_some_and(|m| m.reactions.iter().any(|r| r.failed))
        })
        .await;
    let after_reaction = format!("after the reaction {pid}");
    alice.sends(&after_reaction);
    alice
        .until("the message waits", |messages: &[Message]| {
            messages.iter().any(|m| m.body == after_reaction && m.held)
        })
        .await;
    bob.sets_level(0).await;
    alice.handle.send(MatrixCmd::Discard {
        room_id: alice.room_id.clone(),
        item: mine.clone(),
    });
    alice
        .until(
            "the reaction is gone, the message out",
            |messages: &[Message]| {
                messages
                    .iter()
                    .find(is_mine)
                    .is_some_and(|m| m.reactions.is_empty())
                    && on_server(messages, &after_reaction).is_some()
            },
        )
        .await;
    let after = |seen: &[Value]| says(seen, &after_reaction);
    let seen = bob.sees_soon("the message after the reaction", after).await;
    assert!(
        !seen.iter().any(|event| event["type"] == "m.reaction"),
        "bob never sees the reaction"
    );

    // 3. A deletion refused, discarded: the message stays, here and for bob.
    bob.sets_level(50).await;
    alice.handle.send(MatrixCmd::Redact {
        room_id: alice.room_id.clone(),
        item: mine.clone(),
        reason: None,
    });
    alice
        .until("the deletion fails", |messages: &[Message]| {
            messages
                .iter()
                .find(is_mine)
                .is_some_and(|m| m.delete_error.is_some() && m.kind == MsgKind::Redacted)
        })
        .await;
    let after_deletion = format!("after the deletion {pid}");
    alice.sends(&after_deletion);
    alice
        .until("the message waits", |messages: &[Message]| {
            messages.iter().any(|m| m.body == after_deletion && m.held)
        })
        .await;
    bob.sets_level(0).await;
    alice.handle.send(MatrixCmd::Discard {
        room_id: alice.room_id.clone(),
        item: mine.clone(),
    });
    let messages = alice
        .until(
            "the message is back, the next one out",
            |messages: &[Message]| {
                messages
                    .iter()
                    .find(is_mine)
                    .is_some_and(|m| m.delete_error.is_none() && m.kind == MsgKind::Text)
                    && on_server(messages, &after_deletion).is_some()
            },
        )
        .await;
    let back = messages.iter().find(is_mine).unwrap();
    // Its text is back (the risk: `abort_send` of a deletion of an event on the server
    // must put the content back). With the edit or without, by matrix-sdk-ui:
    // where the timeline applies the message's aggregations afresh (`apply_all`), it
    // applies our pending deletion before `resolve_edits`, so the copy the deletion
    // keeps (`unredacted_item`) is the text from before the edit; aborting the deletion
    // (`unredact`) puts that copy back without resolving the edits again. The edit is
    // still on the server and in the event cache: reopening the room, or a restart,
    // shows it again. So it is left as it is.
    assert!(
        back.body == edited || back.body == original,
        "its text is back: {:?}",
        back.body
    );
    assert!(back.deleted.is_none());
    let after = |seen: &[Value]| says(seen, &after_deletion);
    let seen = bob.sees_soon("the message after the deletion", after).await;
    assert!(
        !seen.iter().any(|event| event["type"] == "m.room.redaction"),
        "no deletion reached the server"
    );
    // Asked of the server: not deleted, its text as it was.
    let event_id = <&matrix_sdk::ruma::EventId>::try_from(mine_id.as_str()).unwrap();
    let asked = in_time("the server has the message", async {
        bob.room.event(event_id, None).await
    });
    let original_event = asked.await.unwrap();
    let original_event: Value = serde_json::from_str(original_event.raw().json().get()).unwrap();
    assert_eq!(
        original_event["content"]["body"],
        Value::from(original.as_str())
    );
    assert!(original_event["unsigned"]["redacted_because"].is_null());

    alice.end().await;
    bob.end().await;
}

/// Alice changes a message that the server has, but whose answer she has not got yet: a proxy holds it, and
/// no sync brings her the message before. Meanwhile her right to write is taken away.
/// So the message is out, and the change of it, which waited beside the send queue, is refused. The chat
/// was open all the time, and shows the change that was refused. `Retry` sends it, `Discard` throws it away,
/// and what she has written since goes out.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver (scripts/dev-homeserver.sh)"]
async fn a_change_that_is_refused_once_its_message_went_out_can_be_retried_or_discarded() {
    logs();
    let pid = std::process::id();
    let proxy = Proxy::start(&homeserver()).await;
    // (To hold the sync back is to wait for its next question.)
    proxy.short_polls(Duration::from_secs(1));
    let bob = Bob::with_a_room(format!("refused change {pid}")).await;
    let mut alice = Alice::in_the_room_of(&bob, proxy.url.clone(), "refused-change").await;
    // (The SDK puts a message that went out into the chat only if it has something of the room already. Until
    // then the chat would go on showing what she changed hers into, also once that is thrown away.)
    alice
        .until("the chat shows something", |messages| !messages.is_empty())
        .await;
    // (Once a sync brings her message, she changes what is at the server, and nothing waits beside.)
    proxy.hold_sync().await;
    for retried in [true, false] {
        let original = format!("original {retried} {pid}");
        let edited = format!("edited {retried} {pid}");
        let after = format!("after {retried} {pid}");
        let held = Rule::on("/send/m.room.message/", Fault::Held);
        proxy.add(held.method("PUT").times(1));
        alice.sends(&original);
        let waiting = |messages: &[Message]| {
            let is_it = |m: &&Message| {
                m.body == original && matches!(m.item, Some(ItemRef::Transaction(_)))
            };
            messages.iter().find(is_it)?.item.clone()
        };
        let messages = alice.until("the message is on its way", |messages| {
            waiting(messages).is_some()
        });
        let item = waiting(&messages.await).unwrap();
        bob.sees_soon("the message", |seen| says(seen, &original))
            .await;
        alice.edits(item, &edited);
        alice.hears_that_it_is_noted().await;
        bob.sets_level(50).await;
        proxy.lets_go();

        let refused = |messages: &[Message]| {
            let is_it = |m: &&Message| m.edit_error.is_some();
            messages.iter().find(is_it).cloned()
        };
        let messages = alice.until("the change is marked", |messages| {
            refused(messages).is_some()
        });
        let message = refused(&messages.await).unwrap();
        assert_eq!(
            message.edit_error.as_deref(),
            Some("not allowed in this room")
        );
        assert_eq!(message.body, edited, "what would be sent, or thrown away");
        let item = message.item.unwrap();
        assert!(matches!(item, ItemRef::Event(_)));
        alice.sends(&after);
        alice
            .until("the next message waits", |messages| {
                messages.iter().any(|m| m.body == after && m.held)
            })
            .await;

        bob.sets_level(0).await;
        let room_id = alice.room_id.clone();
        alice.handle.send(match retried {
            true => MatrixCmd::Retry { room_id, item },
            false => MatrixCmd::Discard { room_id, item },
        });
        let messages = alice.until("no mark is left, and the next one is out", |messages| {
            refused(messages).is_none() && on_server(messages, &after).is_some()
        });
        let messages = messages.await;
        // (That the change is out she hears by a sync, and none comes here.)
        if !retried {
            let all: Vec<_> = messages
                .iter()
                .map(|m| (&m.body, m.edited, m.state))
                .collect();
            assert!(all.iter().any(|(body, ..)| **body == original), "{all:?}");
            assert!(all.iter().all(|(body, ..)| **body != edited), "{all:?}");
        }
        let seen = bob
            .sees_soon("the next message", |seen| says(seen, &after))
            .await;
        let is_changed =
            |event: &Value| event["content"]["m.new_content"]["body"] == edited.as_str();
        assert_eq!(seen.iter().any(is_changed), retried);
    }
    alice.end().await;
    bob.end().await;
}
