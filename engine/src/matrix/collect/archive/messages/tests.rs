use std::collections::{HashMap, HashSet};

use matrix_sdk::deserialized_responses::{
    TimelineEvent, UnableToDecryptInfo, UnableToDecryptReason,
};
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedUserId, user_id};
use serde_json::{Value, json};

use super::build_messages;
use crate::collect::tests::AT;
use crate::matrix::collect::archive::tests::{
    BOB, made_of, msg_json, plain_ev, redaction, render_messages, rules, utd_ev,
};
use crate::matrix::collect::archive::{Yielder, aggregate_events};
use crate::model::{DeletedBy, Message, MsgKind};
use crate::time::Zone;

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
    // The root carries a thread summary with the latest replier, for `Namesakes`.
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
