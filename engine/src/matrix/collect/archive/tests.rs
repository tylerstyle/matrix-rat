use matrix_sdk::deserialized_responses::UnableToDecryptReason;
use matrix_sdk::ruma::{RoomVersionId, user_id};
use serde_json::{Value, json};

use super::*;
use crate::collect::tests::AT;
use crate::model::{DeletedBy, Deletion, MsgKind};
use crate::time::Zone;

fn rules() -> RoomVersionRules {
    RoomVersionId::V11.rules().unwrap()
}

fn plain_ev(val: Value) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> =
        serde_json::from_value(val).expect("raw sync timeline event");
    TimelineEvent::from_plaintext(raw)
}

fn utd_ev(event_id: &str, sender: &str, ts: u64) -> TimelineEvent {
    let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
        "type": "m.room.encrypted",
        "event_id": event_id,
        "sender": sender,
        "origin_server_ts": ts,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "abc",
            "sender_key": "key",
            "device_id": "DEV",
            "session_id": "sess"
        }
    }))
    .unwrap();
    TimelineEvent::from_utd(
        raw,
        UnableToDecryptInfo {
            session_id: Some("sess".to_owned()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    )
}

fn msg_json(event_id: &str, sender: &str, ts: u64, body: &str) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": event_id,
        "sender": sender,
        "origin_server_ts": ts,
        "content": {
            "msgtype": "m.text",
            "body": body
        }
    })
}

fn render_messages(
    messages: Vec<Message>,
    members: &[(String, String)],
    since: Option<u64>,
    cut: Option<Cut>,
) -> (String, usize) {
    let now = crate::collect::tests::written_at();
    let stop = AtomicBool::new(false);
    let (buf, count) = super::super::tests::write_to(
        Vec::new(),
        || messages.iter().cloned(),
        members,
        since,
        cut,
        "Test Room",
        &now,
        &stop,
    )
    .unwrap();
    (String::from_utf8(buf).unwrap(), count)
}

/// The messages of `events` (oldest first) as `@alice:example.org` has them.
async fn made_of(events: Vec<TimelineEvent>) -> Vec<Message> {
    messages_from(
        events,
        &rules(),
        None,
        user_id!("@alice:example.org"),
        &HashSet::new(),
        &Zone::Local.now(),
        &mut Profiles::default(),
        &mut Yielder::new(),
    )
    .await
}

const BOB: &str = "@bob:example.org";

/// The deletion of the event `id` by `sender`, as the server tells it.
fn redaction(id: &str, sender: &str, reason: Option<&str>) -> Value {
    let mut content = json!({ "redacts": id });
    if let Some(reason) = reason {
        content["reason"] = json!(reason);
    }
    json!({
        "type": "m.room.redaction", "event_id": format!("{id}-gone"), "sender": sender,
        "origin_server_ts": AT + 60_000, "redacts": id, "content": content,
    })
}

/// A request to verify stands in an archive in the words the chat has for it, and a
/// reply to it quotes ours, too: the text it brings is for apps that do not know what
/// it is, and says so.
#[tokio::test]
async fn a_request_to_verify_and_a_reply_to_it_are_in_the_chats_words() {
    let mut request = msg_json("$request", BOB, AT, "Your client does not support this");
    request["content"] = json!({
        "msgtype": "m.key.verification.request", "body": request["content"]["body"],
        "from_device": "BOB", "methods": ["m.sas.v1"], "to": "@alice:example.org",
    });
    let mut reply = msg_json("$reply", "@alice:example.org", AT + 1, "on my way");
    reply["content"]["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": "$request" } });
    let messages = made_of(vec![plain_ev(request), plain_ev(reply)]).await;
    assert_eq!(messages[0].body, "Asked to verify");
    assert_eq!(messages[0].kind, MsgKind::Notice);
    assert_eq!(
        messages[1].reply_to,
        Some(("bob".to_owned(), "asked to verify".to_owned()))
    );
    let (file, _) = render_messages(messages, &[], None, None);
    assert!(file.contains("Asked to verify"), "{file}");
    assert!(file.contains("bob: asked to verify"), "{file}");
    assert!(!file.contains("does not support"), "{file}");
}

/// The first line of a room that was made by an upgrade says so, as in the chat, and
/// leads back. Nothing is left to lead anywhere once it is deleted.
#[tokio::test]
async fn the_archive_of_a_room_made_by_an_upgrade_says_so() {
    let created = |old: Value| {
        plain_ev(json!({
            "type": "m.room.create", "event_id": "$create", "sender": BOB,
            "origin_server_ts": AT, "state_key": "",
            "content": { "room_version": "11", "predecessor": old },
        }))
    };
    let old = || json!({ "room_id": "!old:example.org", "event_id": "$last" });
    let messages = made_of(vec![created(old())]).await;
    assert!(messages[0].continues);
    let (file, _) = render_messages(messages, &[], None, None);
    assert!(
        file.contains("bob created this room to continue an older one"),
        "{file}"
    );

    let nowhere = json!({ "room_id": "!old\u{202e}:example.org", "event_id": "$last" });
    let gone = plain_ev(redaction("$create", BOB, None));
    for events in [
        vec![created(Value::Null)],
        vec![created(nowhere)],
        vec![created(old()), gone],
    ] {
        let messages = made_of(events).await;
        assert!(!messages[0].continues);
        assert_eq!(messages[0].body, "bob created the room");
    }
}

/// A deleted message says why it was deleted, as in the chat: whether the server tells
/// it with the message or its deletion comes after it. The file says only that it was.
#[tokio::test]
async fn a_deleted_message_keeps_who_deleted_it_and_why() {
    const MODERATOR: &str = "@mod:example.org";
    let why = |message: &Message| {
        let deleted = message.deleted.clone().expect("it is deleted");
        let by = match deleted.by {
            DeletedBy::Sender => "its sender".to_owned(),
            DeletedBy::Us => "us".to_owned(),
            DeletedBy::Other { user_id, .. } => user_id,
        };
        (by, deleted.reason)
    };
    for (reason, shown) in [
        (Some("off  topic\n\u{202e}"), Some("off topic")),
        (Some(" \u{1b}\u{202e}"), None),
        (None, None),
    ] {
        let because = redaction("$1", MODERATOR, reason);
        let mut emptied = msg_json("$1", BOB, AT, "");
        emptied["content"] = json!({});
        emptied["unsigned"] = json!({ "redacted_because": because });
        let long_ago = vec![plain_ev(emptied)];
        let later = vec![
            plain_ev(msg_json("$1", BOB, AT, "a word too many")),
            plain_ev(because.clone()),
        ];
        let first = vec![
            plain_ev(because),
            plain_ev(msg_json("$1", BOB, AT, "a word too many")),
        ];
        for events in [long_ago, later, first] {
            let messages = made_of(events).await;
            assert_eq!(
                why(&messages[0]),
                (MODERATOR.to_owned(), shown.map(str::to_owned))
            );
            let (file, _) = render_messages(messages, &[], None, None);
            assert!(file.contains("*(message deleted)*"), "{file}");
            assert!(!file.contains("topic"), "{file}");
        }
    }
}

/// A message that cannot be read says why, as far as its event tells. The file says
/// only that it could not be decrypted.
#[tokio::test]
async fn a_message_that_cannot_be_read_says_why() {
    use matrix_sdk::deserialized_responses::WithheldCode;

    use crate::model::UtdWhy;

    let locked = |change: &dyn Fn(&mut Value), withheld_code: Option<WithheldCode>| {
        let mut event: Value =
            serde_json::from_str(utd_ev("$1", BOB, AT).raw().json().get()).unwrap();
        change(&mut event);
        TimelineEvent::from_utd(
            serde_json::from_value(event).unwrap(),
            UnableToDecryptInfo {
                session_id: Some("sess".to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession { withheld_code },
            },
        )
    };
    let as_it_is = |_: &mut Value| {};
    let before = |event: &mut Value| event["unsigned"] = json!({ "membership": "leave" });
    // As one device writes to another, not into a room.
    let strange = |event: &mut Value| {
        event["content"] = json!({
            "algorithm": "m.olm.v1.curve25519-aes-sha2", "sender_key": "key", "ciphertext": {},
        });
    };
    for (event, why) in [
        (locked(&as_it_is, None), UtdWhy::NoKey),
        (locked(&before, None), UtdWhy::SentBeforeJoin),
        (locked(&strange, None), UtdWhy::Unsupported),
        (
            locked(&as_it_is, Some(WithheldCode::Unverified)),
            UtdWhy::WithheldUnverified,
        ),
        (
            locked(&as_it_is, Some(WithheldCode::Blacklisted)),
            UtdWhy::Withheld,
        ),
    ] {
        let messages = made_of(vec![event]).await;
        assert_eq!(messages[0].kind, MsgKind::Undecryptable);
        assert_eq!(messages[0].utd, Some(why));
        assert_eq!(messages[0].body, why.text());
        let (file, _) = render_messages(messages, &[], None, None);
        assert!(file.contains("*(could not be decrypted)*"), "{file}");
        assert!(!file.contains(why.text()), "{file}");
    }
}

/// Whom a message mentions goes with it; after an edit, whom the edit does.
#[tokio::test]
async fn a_message_keeps_whom_it_mentions() {
    let mut said = msg_json("$1", BOB, AT, "look");
    said["content"]["m.mentions"] = json!({ "user_ids": ["@alice:example.org"] });
    let mut edit = msg_json("$2", BOB, AT + 1, "* look here");
    edit["content"]["m.new_content"] =
        json!({ "msgtype": "m.text", "body": "look here", "m.mentions": { "room": true } });
    edit["content"]["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$1" });

    let messages = made_of(vec![plain_ev(said.clone())]).await;
    let mentions = messages[0].mentions.as_ref().expect("somebody");
    assert!(mentions.user_ids.contains(user_id!("@alice:example.org")));
    assert!(!mentions.room);

    let edited = vec![plain_ev(said.clone()), plain_ev(edit.clone())];
    let messages = made_of(edited).await;
    let mentions = messages[0].mentions.as_ref().expect("everybody");
    assert!(mentions.user_ids.is_empty());
    assert!(mentions.room);

    // The edit is gone: whom the message named at first.
    let gone = plain_ev(redaction("$2", BOB, None));
    let messages = made_of(vec![plain_ev(said), plain_ev(edit), gone]).await;
    let mentions = messages[0].mentions.as_ref().expect("somebody again");
    assert!(mentions.user_ids.contains(user_id!("@alice:example.org")));
}

/// Nothing is told any more of what a deleted invitation held: not that it was the
/// second one.
#[tokio::test]
async fn a_repeated_invitation_that_was_deleted_is_only_a_change() {
    let carol = json!({ "membership": "invite", "displayname": "Carol" });
    let again = plain_ev(json!({
        "type": "m.room.member", "event_id": "$again", "sender": BOB,
        "origin_server_ts": AT, "state_key": "@carol:example.org", "content": carol,
        "unsigned": { "prev_content": carol },
    }));
    let messages = made_of(vec![again.clone()]).await;
    assert_eq!(messages[0].body, "Carol was invited again by bob");
    let gone = plain_ev(redaction("$again", BOB, None));
    let messages = made_of(vec![again, gone]).await;
    assert_eq!(messages[0].body, "carol changed membership");
}

#[tokio::test]
async fn empty_room_and_state_only_room_archive_cleanly() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    // Empty room.
    let agg = aggregate_events(Vec::new(), &rules(), &mut yielder).await;
    assert!(agg.items.is_empty());
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    let (md, count) = render_messages(msgs, &[], None, None);
    assert_eq!(count, 0);
    assert!(md.contains("No messages.\n"), "{md}");

    // State-only room (create + name + filtered power_levels + member join).
    let events = vec![
        plain_ev(json!({
            "type": "m.room.create",
            "event_id": "$create",
            "sender": "@alice:example.org",
            "origin_server_ts": AT,
            "state_key": "",
            "content": { "room_version": "11" }
        })),
        plain_ev(json!({
            "type": "m.room.power_levels",
            "event_id": "$pl",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 1,
            "state_key": "",
            "content": {}
        })),
        plain_ev(json!({
            "type": "m.room.name",
            "event_id": "$name",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 2,
            "state_key": "",
            "content": { "name": "Ops" }
        })),
        plain_ev(json!({
            "type": "m.room.member",
            "event_id": "$join",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 3,
            "state_key": "@bob:example.org",
            "content": { "membership": "join", "displayname": "Bob" }
        })),
    ];
    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 3);
    let (md, count) = render_messages(msgs, &[], None, None);
    assert_eq!(count, 3);
    assert!(md.contains("alice created the room"), "{md}");
    assert!(md.contains("alice changed the room name"), "{md}");
    assert!(md.contains("bob joined"), "{md}");
}

#[tokio::test]
async fn edits_reply_edits_caption_edits_and_wrong_sender_edits() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    let events = vec![
        plain_ev(msg_json("$orig", "@alice:example.org", AT, "original text")),
        // Reply to $orig with fallback that must be stripped.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$reply",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 1000,
            "content": {
                "msgtype": "m.text",
                "body": "> <@alice:example.org> original text\n\ninitial reply",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$orig" } }
            }
        })),
        // Edit of $reply by Bob: must preserve in_reply_to and update body.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$reply_edit",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 2000,
            "content": {
                "msgtype": "m.text",
                "body": "* updated reply",
                "m.new_content": { "msgtype": "m.text", "body": "updated reply" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$reply" }
            }
        })),
        // Unauthorized edit of $orig by Bob: MUST NOT apply.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$forged_edit",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 3000,
            "content": {
                "msgtype": "m.text",
                "body": "* forged!",
                "m.new_content": { "msgtype": "m.text", "body": "forged!" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
            }
        })),
        // Valid edit of $orig by Alice: reply quote should see the edited body too.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$orig_edit",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 4000,
            "content": {
                "msgtype": "m.text",
                "body": "* edited original",
                "m.new_content": { "msgtype": "m.text", "body": "edited original" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
            }
        })),
        // Image with caption, followed by caption edit.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$img",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 5000,
            "content": {
                "msgtype": "m.image",
                "body": "old caption",
                "filename": "cat.png",
                "url": "mxc://example.org/cat"
            }
        })),
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$img_edit",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 6000,
            "content": {
                "msgtype": "m.image",
                "body": "* new caption",
                "filename": "cat.png",
                "url": "mxc://example.org/cat",
                "m.new_content": {
                    "msgtype": "m.image",
                    "body": "new caption",
                    "filename": "cat.png",
                    "url": "mxc://example.org/cat"
                },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$img" }
            }
        })),
    ];

    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 3);

    assert_eq!(msgs[0].body, "edited original");
    assert!(msgs[0].edited);

    assert_eq!(msgs[1].body, "updated reply");
    assert!(msgs[1].edited);
    assert_eq!(
        msgs[1].reply_to,
        Some(("alice".to_owned(), "edited original".to_owned()))
    );

    assert!(msgs[2].edited);
    let img = msgs[2].image.as_ref().unwrap();
    assert_eq!(img.name, "cat.png");
    assert_eq!(img.caption.as_deref(), Some("new caption"));
}

#[tokio::test]
async fn wrong_sender_edit_flood_validates_linearly() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    const FORGED: usize = 3_000;
    let mut events = Vec::with_capacity(FORGED + 2);
    events.push(plain_ev(msg_json(
        "$orig",
        "@alice:example.org",
        AT,
        "original",
    )));
    events.push(plain_ev(json!({
        "type": "m.room.message",
        "event_id": "$valid_edit",
        "sender": "@alice:example.org",
        "origin_server_ts": AT + 1,
        "content": {
            "msgtype": "m.text",
            "body": "* winner",
            "m.new_content": { "msgtype": "m.text", "body": "winner" },
            "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
        }
    })));
    for i in 0..FORGED {
        events.push(plain_ev(json!({
            "type": "m.room.message",
            "event_id": format!("$forged_{i}"),
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 2 + i as u64,
            "content": {
                "msgtype": "m.text",
                "body": format!("* forged {i}"),
                "m.new_content": { "msgtype": "m.text", "body": format!("forged {i}") },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$orig" }
            }
        })));
    }

    let mut checks = 0usize;
    let agg = aggregate_events_with(events, &rules(), &mut yielder, |orig, edit| {
        checks += 1;
        default_edit_valid(orig, edit)
    })
    .await;
    assert_eq!(
        checks,
        FORGED + 1,
        "each edit must be validated exactly once (linear), got {checks}"
    );
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "winner");
    assert!(msgs[0].edited);
}

#[tokio::test]
async fn redactions_of_messages_edits_and_duplicate_reactions() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    let events = vec![
        plain_ev(msg_json("$m1", "@alice:example.org", AT, "keep me")),
        // Two edits on $m1, then the second edit is redacted -> reverts to edit 1.
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$e1",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 100,
            "content": {
                "msgtype": "m.text",
                "body": "* v1",
                "m.new_content": { "msgtype": "m.text", "body": "v1" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$m1" }
            }
        })),
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$e2",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 200,
            "content": {
                "msgtype": "m.text",
                "body": "* v2",
                "m.new_content": { "msgtype": "m.text", "body": "v2" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$m1" }
            }
        })),
        plain_ev(json!({
            "type": "m.room.redaction",
            "event_id": "$red_e2",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 300,
            "redacts": "$e2",
            "content": { "redacts": "$e2" }
        })),
        // Duplicate 👍 reactions from Bob; redacting one keeps count 1.
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r1",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 400,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "👍" } }
        })),
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r2",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 401,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "👍" } }
        })),
        plain_ev(json!({
            "type": "m.room.redaction",
            "event_id": "$red_r1",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 402,
            "redacts": "$r1",
            "content": { "redacts": "$r1" }
        })),
        // Single 🎉 reaction from Alice, then redacted -> gone.
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r3",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 403,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m1", "key": "🎉" } }
        })),
        plain_ev(json!({
            "type": "m.room.redaction",
            "event_id": "$red_r3",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 404,
            "redacts": "$r3",
            "content": { "redacts": "$r3" }
        })),
        // Already-redacted reaction returned by /messages must NOT appear as deleted.
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$redacted_rxn",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 405,
            "content": {},
            "unsigned": {
                "redacted_because": {
                    "type": "m.room.redaction",
                    "event_id": "$red_of_rxn",
                    "sender": "@bob:example.org",
                    "origin_server_ts": AT + 406,
                    "redacts": "$redacted_rxn",
                    "content": { "redacts": "$redacted_rxn" }
                }
            }
        })),
        // Message $m2 with a reaction, then $m2 itself is redacted by Carol.
        plain_ev(msg_json("$m2", "@bob:example.org", AT + 500, "delete me")),
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r_m2",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 501,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m2", "key": "❤️" } }
        })),
        plain_ev(json!({
            "type": "m.room.redaction",
            "event_id": "$red_m2",
            "sender": "@carol:example.org",
            "origin_server_ts": AT + 502,
            "redacts": "$m2",
            "content": { "redacts": "$m2" }
        })),
    ];

    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 2);

    assert_eq!(msgs[0].body, "v1");
    assert!(msgs[0].edited);
    assert_eq!(msgs[0].reactions.len(), 1);
    assert_eq!(msgs[0].reactions[0].key, "👍");
    assert_eq!(msgs[0].reactions[0].count, 1);

    assert_eq!(msgs[1].kind, MsgKind::Redacted);
    assert!(msgs[1].reactions.is_empty());
    assert!(!msgs[1].edited);
    assert!(matches!(
        &msgs[1].deleted,
        Some(Deletion {
            by: DeletedBy::Other { user_id, .. },
            ..
        }) if user_id == "@carol:example.org"
    ));
}

#[tokio::test]
async fn thread_replies_ignored_users_out_of_window_replies_and_utd_are_preserved() {
    let own = user_id!("@alice:example.org");
    let ignored: HashSet<OwnedUserId> = [user_id!("@troll:example.org").to_owned()]
        .into_iter()
        .collect();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    // UTD event carrying a cleartext `m.relates_to` reply: must NOT gain a `↪` line.
    let utd_reply_raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
        "type": "m.room.encrypted",
        "event_id": "$secret_reply",
        "sender": "@bob:example.org",
        "origin_server_ts": AT + 5000,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "abc",
            "sender_key": "key",
            "device_id": "DEV",
            "session_id": "sess",
            "m.relates_to": { "m.in_reply_to": { "event_id": "$root" } }
        }
    }))
    .unwrap();
    let utd_reply = TimelineEvent::from_utd(
        utd_reply_raw,
        UnableToDecryptInfo {
            session_id: Some("sess".to_owned()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    );

    let events = vec![
        plain_ev(msg_json("$root", "@alice:example.org", AT, "thread root")),
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$t1",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 1000,
            "content": {
                "msgtype": "m.text",
                "body": "inside thread",
                "m.relates_to": {
                    "rel_type": "m.thread",
                    "event_id": "$root",
                    "is_falling_back": true,
                    "m.in_reply_to": { "event_id": "$root" }
                }
            }
        })),
        plain_ev(msg_json(
            "$ignored_msg",
            "@troll:example.org",
            AT + 2000,
            "spam",
        )),
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$reply_ignored",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 3000,
            "content": {
                "msgtype": "m.text",
                "body": "replying to ignored",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$ignored_msg" } }
            }
        })),
        plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$reply_outside",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 4000,
            "content": {
                "msgtype": "m.text",
                "body": "replying outside window",
                "m.relates_to": { "m.in_reply_to": { "event_id": "$older_not_fetched" } }
            }
        })),
        utd_reply,
    ];

    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 5);
    assert_eq!(msgs[0].body, "thread root");
    // Nit 3: root carries thread summary with latest replier for Namesakes.
    let thread = msgs[0].thread.as_ref().expect("thread summary on root");
    assert_eq!(thread.replies, 1);
    assert_eq!(thread.latest_sender.as_deref(), Some("@bob:example.org"));
    assert_eq!(msgs[1].body, "inside thread");
    assert_eq!(
        msgs[1].reply_to,
        Some(("alice".to_owned(), "thread root".to_owned()))
    );
    assert_eq!(msgs[2].body, "replying to ignored");
    assert_eq!(
        msgs[2].reply_to,
        Some((String::new(), "message from ignored user".to_owned()))
    );
    assert_eq!(msgs[3].body, "replying outside window");
    assert_eq!(
        msgs[3].reply_to,
        Some((String::new(), "an earlier message".to_owned()))
    );
    assert_eq!(msgs[4].kind, MsgKind::Undecryptable);
    assert_eq!(msgs[4].reply_to, None);
    assert_eq!(msgs[4].reply_event, None);
    let (md, _) = render_messages(msgs, &[], None, None);
    let utd_block = md
        .split("\n\n")
        .find(|block| block.contains("*(could not be decrypted)*"))
        .expect("utd paragraph");
    assert!(
        !utd_block.contains('↪') && !utd_block.contains('>'),
        "UTD reply must not gain a reply quote line:\n{utd_block}"
    );
}

#[tokio::test]
async fn page_backward_handles_forged_timestamp_limit_failure_and_stuck_token() {
    let r = rules();
    let day = 86_400_000u64;
    let since = AT - 7 * day;
    let mut yielder = Yielder::new();

    // 1. Single forged old timestamp does NOT end paging before OLDEST (5) old events.
    let page1 = vec![
        plain_ev(msg_json("$n3", "@a:x", AT, "newest")),
        plain_ev(msg_json("$forged", "@a:x", 1, "forged 1970")),
        plain_ev(msg_json("$n2", "@a:x", AT - day, "recent")),
    ];
    let page2: Vec<TimelineEvent> = (0..OLDEST)
        .map(|i| {
            plain_ev(msg_json(
                &format!("$old{i}"),
                "@a:x",
                since - (i as u64 + 1) * 1000,
                "old",
            ))
        })
        .collect();
    let pages = std::sync::Mutex::new(vec![
        Some(RawPage {
            chunk: page1,
            end: Some("t2".to_owned()),
        }),
        Some(RawPage {
            chunk: page2,
            end: Some("t3".to_owned()),
        }),
    ]);
    let res = page_backward_from(
        &r,
        ARCHIVE_EVENTS,
        Some(since),
        &mut yielder,
        |_| {},
        |_, _| {
            let next = pages.lock().unwrap().remove(0);
            async move { next }
        },
    )
    .await;
    assert_eq!(res.cut, None);
    assert!(!res.first_page_failed);
    assert_eq!(res.events.len(), 3 + OLDEST);
    // Reversed to oldest-first: $n3 is last.
    assert_eq!(
        res.events.last().unwrap().event_id().unwrap().as_str(),
        "$n3"
    );

    // 2. Reaching `most` strictly trims to exact `most` newest counted events + Cut::Limit.
    let p = std::sync::Mutex::new(vec![
        Some(RawPage {
            chunk: vec![
                plain_ev(msg_json("$m5", "@a:x", AT, "5")),
                plain_ev(msg_json("$m4", "@a:x", AT - 1, "4")),
                plain_ev(msg_json("$m3", "@a:x", AT - 2, "3")),
            ],
            end: Some("p2".to_owned()),
        }),
        Some(RawPage {
            chunk: vec![
                plain_ev(msg_json("$m2", "@a:x", AT - 3, "2")),
                plain_ev(msg_json("$m1", "@a:x", AT - 4, "1")),
                plain_ev(msg_json("$m0", "@a:x", AT - 5, "0")),
            ],
            end: None,
        }),
    ]);
    let res = page_backward_from(
        &r,
        4,
        None,
        &mut yielder,
        |_| {},
        |_, _| {
            let next = p.lock().unwrap().remove(0);
            async move { next }
        },
    )
    .await;
    assert_eq!(res.cut, Some(Cut::Limit));
    assert_eq!(res.events.len(), 4);
    assert_eq!(
        res.events.first().unwrap().event_id().unwrap().as_str(),
        "$m2"
    );
    assert_eq!(
        res.events.last().unwrap().event_id().unwrap().as_str(),
        "$m5"
    );

    // 3. Failure on second page yields Cut::LoadFailed while keeping already-loaded pages.
    let p = std::sync::Mutex::new(vec![
        Some(RawPage {
            chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
            end: Some("t2".to_owned()),
        }),
        None,
    ]);
    let res = page_backward_from(
        &r,
        100,
        None,
        &mut yielder,
        |_| {},
        |_, _| {
            let next = p.lock().unwrap().remove(0);
            async move { next }
        },
    )
    .await;
    assert_eq!(res.cut, Some(Cut::LoadFailed));
    assert!(!res.first_page_failed);
    assert_eq!(res.events.len(), 1);

    // 4. Stuck token (end == from) yields Cut::LoadFailed rather than claiming complete.
    let p = std::sync::Mutex::new(vec![
        Some(RawPage {
            chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
            end: Some("same".to_owned()),
        }),
        Some(RawPage {
            chunk: Vec::new(),
            end: Some("same".to_owned()),
        }),
    ]);
    let res = page_backward_from(
        &r,
        100,
        None,
        &mut yielder,
        |_| {},
        |_, _| {
            let next = p.lock().unwrap().remove(0);
            async move { next }
        },
    )
    .await;
    assert_eq!(res.cut, Some(Cut::LoadFailed));
    assert_eq!(res.events.len(), 1);

    // 5. MAX_EMPTY_PAGES consecutive empty pages with changing tokens yields Cut::LoadFailed.
    let mut empty_seq: Vec<Option<RawPage>> = (0..MAX_EMPTY_PAGES)
        .map(|i| {
            Some(RawPage {
                chunk: Vec::new(),
                end: Some(format!("tok_{i}")),
            })
        })
        .collect();
    empty_seq.insert(
        0,
        Some(RawPage {
            chunk: vec![plain_ev(msg_json("$a", "@a:x", AT, "a"))],
            end: Some("tok_start".to_owned()),
        }),
    );
    let p = std::sync::Mutex::new(empty_seq);
    let res = page_backward_from(
        &r,
        100,
        None,
        &mut yielder,
        |_| {},
        |_, _| {
            let next = p.lock().unwrap().remove(0);
            async move { next }
        },
    )
    .await;
    assert_eq!(res.cut, Some(Cut::LoadFailed));
    assert_eq!(res.events.len(), 1);
}

#[tokio::test]
async fn first_page_failure_falls_back_to_cached_or_errors_without_writing() {
    let r = rules();
    let mut yielder = Yielder::new();

    // First page fails immediately.
    let failed =
        page_backward_from(&r, 100, None, &mut yielder, |_| {}, |_, _| async { None }).await;
    assert!(failed.first_page_failed);
    assert!(failed.events.is_empty());

    // Case A: local cache has events -> falls back with Cut::LoadFailed.
    let cached_ev = plain_ev(msg_json("$cached", "@a:x", AT, "from cache"));
    let (evs, cut) = resolve_fetched_or_cached(failed, || async { Ok((vec![cached_ev], None, 1)) })
        .await
        .expect("should fall back to cached events");
    assert_eq!(cut, Some(Cut::LoadFailed));
    assert_eq!(evs.len(), 1);

    // Case B: local cache is empty -> returns Err (end-to-end "no file written" through
    // `archive_at` is covered in `collect::tests::first_page_failure_empty_cache_through_archive_at_leaves_no_file`).
    let failed2 =
        page_backward_from(&r, 100, None, &mut yielder, |_| {}, |_, _| async { None }).await;
    let err = resolve_fetched_or_cached(failed2, || async { Ok((Vec::new(), None, 0)) })
        .await
        .expect_err("empty cache after first-page failure must error");
    assert!(!err.to_string().is_empty());
}

#[tokio::test]
async fn reaction_and_edit_redaction_floods_run_linearly() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    let build_rxn_flood = |n: usize| {
        let mut evs = Vec::with_capacity(2 * n + 2);
        evs.push(plain_ev(msg_json(
            "$target",
            "@alice:example.org",
            AT,
            "flood target",
        )));
        for i in 0..n {
            let key = if i % 2 == 0 {
                "👍".to_owned()
            } else {
                format!("k{i}")
            };
            evs.push(plain_ev(json!({
                "type": "m.reaction",
                "event_id": format!("$r_{i}"),
                "sender": format!("@u{i}:example.org"),
                "origin_server_ts": AT + 1 + i as u64,
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$target", "key": key } }
            })));
        }
        evs.push(plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r_keep",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 1 + n as u64,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$target", "key": "⭐" } }
        })));
        for i in 0..n {
            evs.push(plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": format!("$red_r_{i}"),
                "sender": format!("@u{i}:example.org"),
                "origin_server_ts": AT + 2 + (n + i) as u64,
                "redacts": format!("$r_{i}"),
                "content": { "redacts": format!("$r_{i}") }
            })));
        }
        evs
    };

    let build_edit_flood = |n: usize| {
        let mut evs = Vec::with_capacity(2 * n + 2);
        evs.push(plain_ev(msg_json(
            "$m_edit",
            "@alice:example.org",
            AT,
            "original body",
        )));
        evs.push(plain_ev(json!({
            "type": "m.room.message",
            "event_id": "$e_keep",
            "sender": "@alice:example.org",
            "origin_server_ts": AT + 1,
            "content": {
                "msgtype": "m.text",
                "body": "* surviving edit",
                "m.new_content": { "msgtype": "m.text", "body": "surviving edit" },
                "m.relates_to": { "rel_type": "m.replace", "event_id": "$m_edit" }
            }
        })));
        for i in 0..n {
            evs.push(plain_ev(json!({
                "type": "m.room.message",
                "event_id": format!("$e_{i}"),
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 2 + i as u64,
                "content": {
                    "msgtype": "m.text",
                    "body": format!("* v{i}"),
                    "m.new_content": { "msgtype": "m.text", "body": format!("v{i}") },
                    "m.relates_to": { "rel_type": "m.replace", "event_id": "$m_edit" }
                }
            })));
        }
        for i in (0..n).rev() {
            evs.push(plain_ev(json!({
                "type": "m.room.redaction",
                "event_id": format!("$red_e_{i}"),
                "sender": "@alice:example.org",
                "origin_server_ts": AT + 2 + (n + (n - 1 - i)) as u64,
                "redacts": format!("$e_{i}"),
                "content": { "redacts": format!("$e_{i}") }
            })));
        }
        evs
    };

    const N_SMALL: usize = 1_000;
    const N_LARGE: usize = 25_000;

    // 1. Reaction + redaction flood: measure real per-target lookup/scan steps inside
    //    `TargetIndex` and `ReactionOrder` at 1k vs 25k. Linear scaling gives ratio ~25x
    //    and exact `2 * (2*N + 1)` steps (whereas quadratic Vec::retain/position scans in
    //    9375042 would visit ~N*(N+1)/2 > 3e8 entries with ratio ~625x).
    let rxn_small = aggregate_events(build_rxn_flood(N_SMALL), &rules(), &mut yielder).await;
    let rxn_large = aggregate_events(build_rxn_flood(N_LARGE), &rules(), &mut yielder).await;
    assert_eq!(rxn_small.lookup_steps, 2 * (2 * N_SMALL + 1));
    assert_eq!(rxn_large.lookup_steps, 2 * (2 * N_LARGE + 1));
    assert!(
        rxn_large.lookup_steps <= 30 * rxn_small.lookup_steps,
        "reaction flood must scale linearly (1k={}, 25k={})",
        rxn_small.lookup_steps,
        rxn_large.lookup_steps
    );
    let msgs = build_messages(&rxn_large, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].reactions.len(), 1);
    assert_eq!(msgs[0].reactions[0].key, "⭐");
    assert_eq!(msgs[0].reactions[0].count, 1);

    // 2. Edit + redaction flood (reverse order so every redaction removes the winner):
    //    exact `2*N + 1` indexed lookup steps in `ValidEdits` and linear 1k -> 25k ratio.
    let edit_small = aggregate_events(build_edit_flood(N_SMALL), &rules(), &mut yielder).await;
    let mut checks = 0usize;
    let edit_large = aggregate_events_with(
        build_edit_flood(N_LARGE),
        &rules(),
        &mut yielder,
        |orig, edit| {
            checks += 1;
            default_edit_valid(orig, edit)
        },
    )
    .await;
    assert_eq!(checks, N_LARGE + 1);
    assert_eq!(edit_small.lookup_steps, 2 * N_SMALL + 1);
    assert_eq!(edit_large.lookup_steps, 2 * N_LARGE + 1);
    assert!(
        edit_large.lookup_steps <= 30 * edit_small.lookup_steps,
        "edit flood must scale linearly (1k={}, 25k={})",
        edit_small.lookup_steps,
        edit_large.lookup_steps
    );
    let msgs = build_messages(&edit_large, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "surviving edit");
    assert!(msgs[0].edited);
}

#[tokio::test]
async fn reaction_full_removal_uses_swap_remove_order() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    // Add 👍, ❤️, 😂 then redact 👍 -> `IndexMap::swap_remove` moves 😂 into slot 0: [😂, ❤️].
    let events = vec![
        plain_ev(msg_json("$m", "@alice:example.org", AT, "hi")),
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r1",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 1,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m", "key": "👍" } }
        })),
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r2",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 2,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m", "key": "❤️" } }
        })),
        plain_ev(json!({
            "type": "m.reaction",
            "event_id": "$r3",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 3,
            "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$m", "key": "😂" } }
        })),
        plain_ev(json!({
            "type": "m.room.redaction",
            "event_id": "$red1",
            "sender": "@bob:example.org",
            "origin_server_ts": AT + 4,
            "redacts": "$r1",
            "content": { "redacts": "$r1" }
        })),
    ];

    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    let keys: Vec<&str> = msgs[0].reactions.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["😂", "❤️"]);
}

#[tokio::test]
async fn poll_responses_with_equal_timestamps_follow_chronological_seq_deterministically() {
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();

    // Run with many distinct event-ID pairs so HashMap iteration order varies across
    // trials: with equal origin_server_ts, ruma keeps the first response in iterator
    // order, which must always be the chronologically earlier `seq` ("opt-a").
    for trial in 0..20 {
        let events = vec![
            plain_ev(json!({
                "type": "org.matrix.msc3381.poll.start",
                "event_id": "$poll",
                "sender": "@alice:example.org",
                "origin_server_ts": AT,
                "content": {
                    "org.matrix.msc3381.poll.start": {
                        "question": { "org.matrix.msc1767.text": "Lunch?" },
                        "kind": "org.matrix.msc3381.poll.disclosed",
                        "max_selections": 1,
                        "answers": [
                            { "id": "opt-a", "org.matrix.msc1767.text": "Pizza" },
                            { "id": "opt-b", "org.matrix.msc1767.text": "Tacos" }
                        ]
                    }
                }
            })),
            plain_ev(json!({
                "type": "org.matrix.msc3381.poll.response",
                "event_id": format!("$vote_first_{trial}_zzz"),
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 100,
                "content": {
                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll" },
                    "org.matrix.msc3381.poll.response": { "answers": ["opt-a"] }
                }
            })),
            plain_ev(json!({
                "type": "org.matrix.msc3381.poll.response",
                "event_id": format!("$vote_second_{trial}_aaa"),
                "sender": "@bob:example.org",
                "origin_server_ts": AT + 100,
                "content": {
                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll" },
                    "org.matrix.msc3381.poll.response": { "answers": ["opt-b"] }
                }
            })),
        ];
        let agg = aggregate_events(events, &rules(), &mut yielder).await;
        let msgs = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
        let poll = msgs[0].poll.as_ref().expect("poll message");
        assert_eq!(
            poll.answers[0].votes, 1,
            "trial {trial}: chronologically first equal-ts response must win deterministically"
        );
        assert_eq!(poll.answers[1].votes, 0, "trial {trial}");
    }
}

#[tokio::test]
async fn wait_for_room_keys_handles_lag_idle_from_last_fetch_no_wait_and_room_filter() {
    use matrix_sdk_base::crypto::types::EventEncryptionAlgorithm;
    use matrix_sdk_base::crypto::vodozemac::Curve25519PublicKey;

    let mut yielder = Yielder::new();
    let target_room = matrix_sdk::ruma::room_id!("!target:example.org");
    let other_room = matrix_sdk::ruma::room_id!("!other:example.org");
    let sender_key = Curve25519PublicKey::from_bytes([7u8; 32]);
    let key_info = |room_id: &RoomId, sid: &str| RoomKeyInfo {
        algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
        room_id: room_id.to_owned(),
        sender_key,
        session_id: sid.to_owned(),
    };
    let make_utd = |id: &str, sid: &str| {
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": id,
            "sender": "@bob:example.org",
            "origin_server_ts": AT,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "k",
                "device_id": "D",
                "session_id": sid
            }
        }))
        .unwrap();
        TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some(sid.to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        )
    };
    let evs = vec![
        make_utd("$u1", "missing-sess"),
        make_utd("$u2", "arrived-sess"),
    ];

    // 1. Missing keys: keys for ANOTHER room are ignored and do NOT reset the idle timer;
    //    stops at idle_wait (far below max_wait) and retries 0 UTDs.
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream1 = futures::stream::poll_fn(move |cx| rx1.poll_recv(cx));
    futures::pin_mut!(stream1);
    let _ = tx1.send(Ok(vec![key_info(other_room, "missing-sess")]));
    let needed1: HashSet<String> = ["missing-sess".to_owned()].into_iter().collect();
    let mut arrived1 = HashSet::new();
    let mut lagged1 = false;
    let mut lag_count1 = 0usize;
    let t0 = crate::time::Instant::now();
    wait_for_room_keys(
        stream1,
        target_room,
        &needed1,
        &mut arrived1,
        &mut lagged1,
        &mut lag_count1,
        t0,
        Duration::from_secs(5),
        Duration::from_millis(80),
        &mut yielder,
    )
    .await;
    let elapsed1 = t0.elapsed();
    assert!(
        elapsed1 < Duration::from_millis(800),
        "missing key must stop at idle_wait, not 5 s (took {elapsed1:?})"
    );
    assert!(arrived1.is_empty());
    assert!(!lagged1);
    assert_eq!(lag_count1, 0);
    assert!(utd_indices_to_retry(&evs, &arrived1, lagged1).is_empty());

    // 2. (a) Broadcast lag: stream yields Err(()) without delivering the session ID ->
    //    `lagged` becomes true and `utd_indices_to_retry` falls back to ALL UTDs.
    let (tx_lag, mut rx_lag) =
        tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream_lag = futures::stream::poll_fn(move |cx| rx_lag.poll_recv(cx));
    futures::pin_mut!(stream_lag);
    let _ = tx_lag.send(Err(()));
    drop(tx_lag);
    let mut arrived_lag = HashSet::new();
    let mut lagged = false;
    let mut lag_count = 0usize;
    wait_for_room_keys(
        stream_lag,
        target_room,
        &needed1,
        &mut arrived_lag,
        &mut lagged,
        &mut lag_count,
        crate::time::Instant::now(),
        Duration::from_secs(5),
        Duration::from_millis(80),
        &mut yielder,
    )
    .await;
    assert!(lagged, "Lagged stream error must flip lagged=true");
    assert_eq!(lag_count, 1);
    assert_eq!(utd_indices_to_retry(&evs, &arrived_lag, lagged), vec![0, 1]);

    // 3. (b) Idle clock starts at `last_page_fetch`: if `last_page_fetch` is already
    //    older than `idle_wait`, `wait_for_room_keys` returns immediately (0 wait).
    let (_tx_old, mut rx_old) =
        tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream_old = futures::stream::poll_fn(move |cx| rx_old.poll_recv(cx));
    futures::pin_mut!(stream_old);
    let old_fetch = crate::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(90)).await;
    let mut arrived_old = HashSet::new();
    let mut lagged_old = false;
    let mut lag_count_old = 0usize;
    let t_old = crate::time::Instant::now();
    wait_for_room_keys(
        stream_old,
        target_room,
        &needed1,
        &mut arrived_old,
        &mut lagged_old,
        &mut lag_count_old,
        old_fetch,
        Duration::from_secs(5),
        Duration::from_millis(60),
        &mut yielder,
    )
    .await;
    assert!(
        t_old.elapsed() < Duration::from_millis(40),
        "expired idle window from last_page_fetch must return immediately (took {:?})",
        t_old.elapsed()
    );

    // 4. (c) M3 fallback (`first_page_failed`) sets `fetched_any_page = false` so no
    //    server-key wait is triggered at all.
    let failed = page_backward_from(
        &rules(),
        100,
        None,
        &mut yielder,
        |_| {},
        |_, _| async { None },
    )
    .await;
    assert!(failed.first_page_failed);
    assert!(!failed.fetched_any_page);
    assert!(failed.last_page_fetch.is_none());

    // 5. (e) Arrived key for `target_room` (backup OR to-device): stops immediately well
    //    before idle_wait and selects ONLY the UTD whose session arrived.
    let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<RoomKeyInfo>, ()>>();
    let stream2 = futures::stream::poll_fn(move |cx| rx2.poll_recv(cx));
    futures::pin_mut!(stream2);
    let info2 = key_info(target_room, "arrived-sess");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = tx2.send(Ok(vec![info2]));
    });
    let needed2: HashSet<String> = ["arrived-sess".to_owned()].into_iter().collect();
    let mut arrived2 = HashSet::new();
    let mut lagged2 = false;
    let mut lag_count2 = 0usize;
    let t1 = crate::time::Instant::now();
    wait_for_room_keys(
        stream2,
        target_room,
        &needed2,
        &mut arrived2,
        &mut lagged2,
        &mut lag_count2,
        t1,
        Duration::from_secs(5),
        Duration::from_secs(1),
        &mut yielder,
    )
    .await;
    assert!(
        t1.elapsed() < Duration::from_millis(400),
        "must stop immediately once all needed sessions arrive"
    );
    assert!(!lagged2);
    assert_eq!(lag_count2, 0);
    assert_eq!(utd_indices_to_retry(&evs, &arrived2, lagged2), vec![1]);

    // 6. Concurrent draining during page fetch avoids lag on a capacity-10 broadcast
    //    channel when 25 session batches arrive while the page future is pending.
    let (btx, mut brx) = tokio::sync::broadcast::channel::<Vec<RoomKeyInfo>>(10);
    let bstream = futures::stream::unfold(&mut brx, |rx| async move {
        match rx.recv().await {
            Ok(v) => Some((Ok(v), rx)),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => Some((Err(n), rx)),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
        }
    });
    futures::pin_mut!(bstream);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let room_owned = target_room.to_owned();
    tokio::spawn(async move {
        for i in 0..25 {
            let _ = btx.send(vec![RoomKeyInfo {
                algorithm: EventEncryptionAlgorithm::MegolmV1AesSha2,
                room_id: room_owned.clone(),
                sender_key,
                session_id: format!("conc-sess-{i}"),
            }]);
            tokio::task::yield_now().await;
        }
        let _ = done_tx.send(());
    });
    let mut arrived_c = HashSet::new();
    let mut lagged_c = false;
    let mut lag_count_c = 0usize;
    let _ = await_while_draining_keys(
        done_rx,
        Some(bstream.as_mut()),
        target_room,
        &mut arrived_c,
        &mut lagged_c,
        &mut lag_count_c,
    )
    .await;
    let _ = drain_ready_keys(
        bstream.as_mut(),
        target_room,
        &mut arrived_c,
        &mut lagged_c,
        &mut lag_count_c,
    )
    .await;
    assert!(
        !lagged_c,
        "concurrent draining must not lag capacity-10 channel"
    );
    assert_eq!(lag_count_c, 0);
    assert_eq!(arrived_c.len(), 25);
}

#[tokio::test]
async fn dedup_keeps_first_position_and_prefers_decrypted_over_utd() {
    let mut yielder = Yielder::new();
    let events = vec![
        utd_ev("$x", "@a:x", AT),
        plain_ev(msg_json("$y", "@a:x", AT + 1, "middle")),
        plain_ev(msg_json("$x", "@a:x", AT, "decrypted!")),
        utd_ev("$x", "@a:x", AT),
    ];
    let deduped = dedup_raw_events(events, &mut yielder).await;
    assert_eq!(deduped.len(), 2);
    assert_eq!(deduped[0].event_id().unwrap().as_str(), "$x");
    assert!(!deduped[0].kind.is_utd());
    assert_eq!(deduped[1].event_id().unwrap().as_str(), "$y");
}

#[tokio::test]
async fn grouped_utd_retry_probes_once_per_session_over_thousand_events() {
    struct MockDecrypter {
        good_session: &'static str,
        attempts: usize,
    }
    impl UtdDecrypter for MockDecrypter {
        async fn decrypt(&mut self, event: &TimelineEvent) -> Option<TimelineEvent> {
            self.attempts += 1;
            let sid = utd_session_id(event)?;
            if sid == self.good_session {
                let id = event.event_id()?.to_string();
                Some(plain_ev(msg_json(&id, "@a:x", AT, "decrypted")))
            } else {
                None
            }
        }
    }

    const TOTAL: usize = 1_000;
    let sessions = ["sess-missing-a", "sess-good", "sess-missing-b"];
    let mut events = Vec::with_capacity(TOTAL);
    let mut good_count = 0usize;
    for i in 0..TOTAL {
        let sid = sessions[i % 3];
        if sid == "sess-good" {
            good_count += 1;
        }
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(json!({
            "type": "m.room.encrypted",
            "event_id": format!("$utd-{i}"),
            "sender": "@a:x",
            "origin_server_ts": AT + i as u64,
            "content": {
                "algorithm": "m.megolm.v1.aes-sha2",
                "ciphertext": "abc",
                "sender_key": "key",
                "device_id": "DEV",
                "session_id": sid
            }
        }))
        .unwrap();
        events.push(TimelineEvent::from_utd(
            raw,
            UnableToDecryptInfo {
                session_id: Some(sid.to_owned()),
                reason: UnableToDecryptReason::MissingMegolmSession {
                    withheld_code: None,
                },
            },
        ));
    }
    assert_eq!(good_count, 333);

    let mut yielder = Yielder::new();
    let mut mock = MockDecrypter {
        good_session: "sess-good",
        attempts: 0,
    };
    let all_indices: Vec<usize> = (0..TOTAL).collect();
    decrypt_utd_indices_with(&mut events, all_indices, &mut yielder, &mut mock).await;

    // 3 sessions probed once each, plus the decryptable session's remaining (good_count - 1)
    // events; the two undecryptable sessions stop after their single probe.
    let expected_attempts = 3 + (good_count - 1);
    assert_eq!(mock.attempts, expected_attempts);
    assert_eq!(
        events.iter().filter(|e| !e.kind.is_utd()).count(),
        good_count
    );
    assert_eq!(
        events.iter().filter(|e| e.kind.is_utd()).count(),
        TOTAL - good_count
    );
}

#[test]
fn explicit_dialog_file_name_overrides_worker_clock() {
    let later = Zone::Local.at(Zone::Local
        .earliest(jiff::civil::date(2026, 11, 29).at(14, 6, 30, 0))
        .unwrap());
    let dialog_name = "Test-Lounge-2026-11-29-1405.md";
    assert_eq!(
        resolve_archive_name(
            Some(dialog_name),
            "Test Lounge",
            &crate::files::SaveTo::Download,
            &later,
        ),
        dialog_name
    );
    assert_eq!(
        resolve_archive_name(
            Some("Test-Lounge-2026-11-28.md"),
            "Test Lounge",
            &crate::files::SaveTo::Dir("/tmp".into()),
            &later,
        ),
        "Test-Lounge-2026-11-28.md"
    );
    assert_eq!(
        resolve_archive_name(
            Some("../Test-Lounge-2026-11-29-1405.md"),
            "Test Lounge",
            &crate::files::SaveTo::Download,
            &later,
        ),
        dialog_name
    );
    // Without an explicit name (legacy test path), falls back to `now`.
    assert_eq!(
        resolve_archive_name(None, "Test Lounge", &crate::files::SaveTo::Download, &later),
        "Test-Lounge-2026-11-29-1406.md"
    );
}

#[tokio::test]
async fn archived_second_invitation_says_invited_again() {
    let member_ev = |id: &str, ts: u64, prev_membership: &str, membership: &str| {
        plain_ev(json!({
            "type": "m.room.member",
            "event_id": id,
            "sender": "@alice:example.org",
            "state_key": "@bob:example.org",
            "origin_server_ts": ts,
            "content": {
                "membership": membership,
                "displayname": "Bob"
            },
            "unsigned": {
                "prev_content": {
                    "membership": prev_membership,
                    "displayname": "Bob"
                }
            }
        }))
    };
    let events = vec![
        member_ev("$1", AT, "leave", "invite"),
        member_ev("$2", AT + 1000, "invite", "invite"),
        member_ev("$3", AT + 2000, "join", "join"),
    ];
    let own = user_id!("@alice:example.org");
    let ignored = HashSet::new();
    let profiles = HashMap::new();
    let now = Zone::Local.now();
    let mut yielder = Yielder::new();
    let agg = aggregate_events(events, &rules(), &mut yielder).await;
    let messages = build_messages(&agg, &profiles, own, &ignored, &now, &mut yielder).await;
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert!(
        messages[0].body.contains("was invited by"),
        "{:?}",
        messages[0].body
    );
    assert!(
        messages[1].body.contains("was invited again by"),
        "{:?}",
        messages[1].body
    );
    assert!(
        messages[2].body.contains("changed membership"),
        "{:?}",
        messages[2].body
    );
}
