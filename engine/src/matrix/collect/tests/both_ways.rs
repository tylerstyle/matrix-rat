//! A message is the same whichever way it is made: from the SDK's timeline, as the chat has it, and
//! from its events alone, as the archive, the gallery and an agent's older messages have it.

use std::time::Duration;

use futures::StreamExt;

use crate::matrix::collect::{apply_diffs, archive};
use crate::matrix::direct::Door;
use crate::model::Message;
use crate::time::Zone;

/// The messages of a room that holds `events` (oldest first), made both ways: from its
/// timeline, as the chat shows them, on a homeserver made up for it, and from the events
/// alone, as the archive, the gallery and an agent's older messages have them. Those come
/// twice: made of the `events` as they are, and of what the room's cache here keeps of
/// them, where a deletion that came later has been applied.
///
/// The chat's are waited for until they say the same as the last by `carried`, or
/// nothing more comes: what is still different then is for the caller to find.
async fn both_ways(
    events: Vec<serde_json::Value>,
    carried: impl Fn(&Message) -> String,
) -> (Vec<Message>, [Vec<Message>; 2]) {
    use matrix_sdk::deserialized_responses::{TimelineEvent, TimelineEventKind};
    use matrix_sdk::ruma::{EventId, RoomId, RoomVersionId, user_id};
    use serde_json::json;

    use crate::matrix::rooms::tests::fake_client_with_cache;
    use crate::matrix::spaces::fake;

    const ROOM: &str = "!both-ways:localhost";
    let mut room = fake::joined(false, vec![]);
    room["timeline"]["events"] = json!(events);
    let server = fake::Server::start(json!({ "join": { ROOM: room } })).await;
    let client = fake_client_with_cache(&server.url).await;
    let room = client.get_room(<&RoomId>::try_from(ROOM).unwrap()).unwrap();
    let own = user_id!("@alice:localhost");
    let ignored = std::collections::HashSet::new();
    let timeline = crate::matrix::collect::open(&Door::default(), &room)
        .await
        .unwrap();
    let (mut items, mut changes) = timeline.subscribe().await;
    // It begins with the newest few; the others were synced, too, and no server has more.
    for _ in 0..events.len() {
        if !matches!(timeline.paginate_backwards(100).await, Ok(false)) {
            break;
        }
    }

    // As the server tells them, whole; with an encrypted one goes what the client found
    // when it tried to read it.
    let (cache, _drop) = crate::matrix::cache::room(&room).await.unwrap();
    let (mut raw, mut kept_here) = (Vec::new(), Vec::new());
    for event in events {
        let id = <&EventId>::try_from(event["event_id"].as_str().unwrap()).unwrap();
        let kept = cache.find_event(id).await.unwrap().expect("it was synced");
        let told = serde_json::from_value(event).unwrap();
        raw.push(match &kept.kind {
            TimelineEventKind::UnableToDecrypt { utd_info, .. } => {
                TimelineEvent::from_utd(told, utd_info.clone())
            }
            TimelineEventKind::Decrypted(_) | TimelineEventKind::PlainText { .. } => {
                TimelineEvent::from_plaintext(told)
            }
        });
        kept_here.push(kept);
    }
    let rules = RoomVersionId::V11.rules().unwrap();
    let mut found = [raw, kept_here].map(|events| (events, Vec::new()));
    for (events, messages) in &mut found {
        *messages = archive::messages_from(
            std::mem::take(events),
            &rules,
            Some(&room),
            own,
            &ignored,
            &Zone::Local.now(),
            &mut archive::Profiles::default(),
            &mut archive::Yielder::new(),
        )
        .await;
    }
    let found = found.map(|(_, messages)| messages);

    let said = |messages: &[Message]| messages.iter().map(&carried).collect::<Vec<_>>();
    let wanted = said(&found[1]);
    loop {
        let shown: Vec<Message> =
            crate::matrix::collect::messages_of(&items, own, &ignored).collect();
        if said(&shown) == wanted {
            return (shown, found);
        }
        match tokio::time::timeout(Duration::from_secs(5), changes.next()).await {
            Ok(Some(diffs)) => apply_diffs(&mut items, diffs),
            Ok(None) | Err(_) => return (shown, found),
        };
    }
}

/// The message of the event `id` among `messages`.
fn of_event<'a>(messages: &'a [Message], id: &str) -> &'a Message {
    let message = messages.iter().find(|m| m.event_id() == Some(id));
    message.unwrap_or_else(|| panic!("no {id}"))
}

/// Everything that is in a room is the same message in the chat and from its events
/// alone, but for what only a chat that is open knows.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_the_same_in_the_chat_and_from_its_events_alone() {
    use std::collections::{BTreeMap, BTreeSet};

    use matrix_sdk::ruma::RoomVersionId;
    use matrix_sdk_base::apply_redaction;
    use serde_json::{Value, json};

    use crate::collect::tests::AT;
    use crate::matrix::rooms::reuse::whole;
    use crate::matrix::spaces::fake;
    use crate::model::UtdWhy;

    const ALICE: &str = "@alice:localhost";
    const BOB: &str = "@bob:localhost";
    const CAROL: &str = "@carol:localhost";
    const DAVE: &str = "@dave:localhost";
    let mut events: Vec<Value> = Vec::new();
    let mut add = |id: &str, sender: &str, kind: &str, content: Value, more: Value| {
        let mut event = json!({
            "type": kind, "event_id": id, "sender": sender,
            "origin_server_ts": AT + 1000 * events.len() as u64, "content": content,
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            event[key] = value.clone();
        }
        events.push(event);
    };
    let state = |key: &str| json!({ "state_key": key });
    let text = |body: &str| json!({ "msgtype": "m.text", "body": body });
    let file = |kind: &str, name: &str, info: Value| {
        json!({
            "msgtype": kind, "body": name, "info": info,
            "url": format!("mxc://localhost/{name}"),
        })
    };
    let answer = |body: &str, to: &str| {
        json!({
            "msgtype": "m.text", "body": body,
            "m.relates_to": { "m.in_reply_to": { "event_id": to } },
        })
    };
    let redaction = |id: &str, reason: &str| {
        (
            json!({ "redacts": id, "reason": reason }),
            json!({ "redacts": id }),
        )
    };
    const SAID: &str = "m.room.message";

    // Who came, and what was set.
    add(
        "$create",
        BOB,
        "m.room.create",
        json!({
            "creator": BOB, "room_version": "11",
            "predecessor": { "room_id": "!old:localhost", "event_id": "$last" },
        }),
        state(""),
    );
    let bob = json!({ "membership": "join", "displayname": "Bob\u{1b}[31m" });
    add("$bob", BOB, "m.room.member", bob.clone(), state(BOB));
    let invited = json!({ "membership": "invite", "displayname": "Carol" });
    add(
        "$invited",
        BOB,
        "m.room.member",
        invited.clone(),
        state(CAROL),
    );
    let again = |sender: &str, before: &Value| {
        json!({
            "state_key": CAROL,
            "unsigned": { "prev_content": before, "prev_sender": sender },
        })
    };
    add(
        "$again",
        BOB,
        "m.room.member",
        invited.clone(),
        again(BOB, &invited),
    );
    add(
        "$withdrawn",
        BOB,
        "m.room.member",
        invited.clone(),
        again(BOB, &invited),
    );
    add(
        "$renamed",
        BOB,
        "m.room.member",
        json!({ "membership": "join", "displayname": "Bob" }),
        json!({ "state_key": BOB, "unsigned": { "prev_content": bob } }),
    );
    add(
        "$name",
        BOB,
        "m.room.name",
        json!({ "name": "Ops" }),
        state(""),
    );
    add(
        "$topic",
        BOB,
        "m.room.topic",
        json!({ "topic": "Work" }),
        state(""),
    );
    add(
        "$avatar",
        BOB,
        "m.room.avatar",
        json!({ "url": "mxc://localhost/room" }),
        state(""),
    );
    add(
        "$encryption",
        BOB,
        "m.room.encryption",
        json!({ "algorithm": "m.megolm.v1.aes-sha2" }),
        state(""),
    );
    // What Dave was before, who changed it, and what he is then.
    for (id, by, before, after) in [
        ("$asked", DAVE, "leave", "knock"),
        ("$let-in", BOB, "knock", "invite"),
        ("$came", DAVE, "invite", "join"),
        ("$left", DAVE, "join", "leave"),
        ("$kicked", BOB, "join", "leave"),
        ("$refused", DAVE, "invite", "leave"),
        ("$not-invited", BOB, "invite", "leave"),
        ("$banned", BOB, "join", "ban"),
        ("$unbanned", BOB, "ban", "leave"),
    ] {
        let was = json!({ "membership": before, "displayname": "Dave" });
        add(
            id,
            by,
            "m.room.member",
            json!({ "membership": after, "displayname": "Dave" }),
            json!({
                "state_key": DAVE,
                "unsigned": { "prev_content": was, "prev_sender": BOB },
            }),
        );
    }

    // What was said.
    add(
        "$text",
        BOB,
        SAID,
        json!({
            "msgtype": "m.text", "body": "one\u{1b}[31m\ntwo",
            "format": "org.matrix.custom.html", "formatted_body": "<b>one</b><br>two",
            "m.mentions": { "user_ids": [ALICE] },
        }),
        Value::Null,
    );
    add(
        "$emote",
        ALICE,
        SAID,
        json!({ "msgtype": "m.emote", "body": "waves" }),
        Value::Null,
    );
    add(
        "$notice",
        BOB,
        SAID,
        json!({ "msgtype": "m.notice", "body": "a bot's words" }),
        Value::Null,
    );
    let info = json!({ "mimetype": "image/png", "w": 64, "h": 32, "size": 500 });
    add(
        "$picture",
        BOB,
        SAID,
        file("m.image", "p.png", info.clone()),
        Value::Null,
    );
    add(
        "$file",
        BOB,
        SAID,
        file("m.file", "f.pdf", json!({ "size": 9 })),
        Value::Null,
    );
    let mut voice = file(
        "m.audio",
        "v.ogg",
        json!({ "mimetype": "audio/ogg", "duration": 2000 }),
    );
    voice["org.matrix.msc3245.voice"] = json!({});
    voice["org.matrix.msc1767.audio"] = json!({ "duration": 2000, "waveform": [1, 500, 1024] });
    add("$voice", BOB, SAID, voice, Value::Null);
    add(
        "$sound",
        BOB,
        SAID,
        file("m.audio", "s.mp3", json!({ "size": 9 })),
        Value::Null,
    );
    add(
        "$video",
        BOB,
        SAID,
        file("m.video", "m.mp4", json!({ "duration": 5 })),
        Value::Null,
    );
    add(
        "$place",
        BOB,
        SAID,
        json!({ "msgtype": "m.location", "body": "the bridge", "geo_uri": "geo:1.5,2.5" }),
        Value::Null,
    );
    add(
        "$sticker",
        BOB,
        "m.sticker",
        json!({ "body": "a cat", "url": "mxc://localhost/cat", "info": info }),
        Value::Null,
    );
    for id in ["$poll", "$open-poll"] {
        add(
            id,
            BOB,
            "org.matrix.msc3381.poll.start",
            json!({
                "org.matrix.msc1767.text": "Tea?",
                "org.matrix.msc3381.poll.start": {
                    "kind": "org.matrix.msc3381.poll.disclosed", "max_selections": 1,
                    "question": { "org.matrix.msc1767.text": "Tea?" },
                    "answers": [
                        { "id": "yes", "org.matrix.msc1767.text": "Yes" },
                        { "id": "no", "org.matrix.msc1767.text": "No" },
                    ],
                },
            }),
            Value::Null,
        );
    }
    add(
        "$vote",
        ALICE,
        "org.matrix.msc3381.poll.response",
        json!({
            "org.matrix.msc3381.poll.response": { "answers": ["yes"] },
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll" },
        }),
        Value::Null,
    );
    add(
        "$request",
        BOB,
        SAID,
        json!({
            "msgtype": "m.key.verification.request", "body": "Get a better client",
            "from_device": "BOB", "methods": ["m.sas.v1"], "to": ALICE,
        }),
        Value::Null,
    );
    add(
        "$to-request",
        ALICE,
        SAID,
        answer("on my way", "$request"),
        Value::Null,
    );
    add(
        "$to-text",
        ALICE,
        SAID,
        answer("right", "$text"),
        Value::Null,
    );
    add(
        "$to-picture",
        ALICE,
        SAID,
        answer("nice", "$picture"),
        Value::Null,
    );
    add(
        "$to-sticker",
        ALICE,
        SAID,
        answer("meow", "$sticker"),
        Value::Null,
    );

    add(
        "$call",
        BOB,
        "m.call.invite",
        json!({
            "call_id": "c", "party_id": "p", "lifetime": 60000, "version": "1",
            "offer": { "type": "offer", "sdp": "x" },
        }),
        Value::Null,
    );
    add(
        "$ringing",
        BOB,
        "m.rtc.notification",
        json!({
            "sender_ts": AT, "lifetime": 30000, "notification_type": "ring",
            "m.mentions": { "room": true },
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$member" },
        }),
        Value::Null,
    );
    add(
        "$live-place",
        BOB,
        "org.matrix.msc3672.beacon_info",
        json!({
            "live": true, "timeout": 60000, "org.matrix.msc3488.ts": AT,
            "org.matrix.msc3488.asset": { "type": "m.self" },
        }),
        state(BOB),
    );
    add(
        "$unheard-of",
        BOB,
        SAID,
        json!({ "msgtype": "org.example.dance", "body": "dances" }),
        Value::Null,
    );
    add(
        "$other-kind",
        BOB,
        "org.example.kind",
        json!({ "body": "something else" }),
        Value::Null,
    );
    add(
        "$broken",
        BOB,
        SAID,
        json!({ "msgtype": "m.text", "body": 5 }),
        Value::Null,
    );

    // What was changed afterwards.
    add("$edited", BOB, SAID, text("frist"), Value::Null);
    let mut edit = text("* first");
    edit["m.new_content"] = json!({
        "msgtype": "m.text", "body": "first", "m.mentions": { "user_ids": [CAROL] },
    });
    edit["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$edited" });
    add("$edit", BOB, SAID, edit, Value::Null);
    for (id, sender, key) in [("$r1", ALICE, "👍"), ("$r2", BOB, "👍"), ("$r3", BOB, "🎉")] {
        let to = json!({ "rel_type": "m.annotation", "event_id": "$text", "key": key });
        add(
            id,
            sender,
            "m.reaction",
            json!({ "m.relates_to": to }),
            Value::Null,
        );
    }

    // What was deleted: long ago, so that nothing of it is left on the server, and
    // while we had it.
    for (id, sender, by) in [("$gone", BOB, BOB), ("$removed", BOB, ALICE)] {
        let (content, _) = redaction(id, "off  topic\n\u{202e}");
        let because = json!({
            "type": "m.room.redaction", "event_id": format!("{id}-by"), "sender": by,
            "origin_server_ts": AT + 90_000, "content": content, "redacts": id,
        });
        add(
            id,
            sender,
            SAID,
            json!({}),
            json!({ "unsigned": { "redacted_because": because } }),
        );
    }
    add("$late", BOB, SAID, text("never mind"), Value::Null);
    for (id, of) in [("$d1", "$late"), ("$d2", "$withdrawn")] {
        let (content, more) = redaction(of, "a slip");
        add(id, BOB, "m.room.redaction", content, more);
    }

    // What cannot be read: sent before we came, and in a way nobody knows.
    add(
        "$before",
        BOB,
        "m.room.encrypted",
        fake::locked(),
        json!({ "unsigned": { "membership": "leave" } }),
    );
    add(
        "$strange",
        BOB,
        "m.room.encrypted",
        json!({ "algorithm": "m.unheard.of", "ciphertext": "x" }),
        Value::Null,
    );
    add(
        "$other-way",
        BOB,
        "m.room.encrypted",
        json!({
            "algorithm": "m.olm.v1.curve25519-aes-sha2", "sender_key": "k", "ciphertext": {},
        }),
        Value::Null,
    );

    // What is in the room only in its deleted forms: these change another message.
    add("$kept", BOB, SAID, text("as it was"), Value::Null);
    let mut edit = text("* as it is not");
    edit["m.new_content"] = text("as it is not");
    edit["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$kept" });
    add("$undone-edit", BOB, SAID, edit, Value::Null);
    add(
        "$undone-reaction",
        CAROL,
        "m.reaction",
        json!({
            "m.relates_to": {
                "rel_type": "m.annotation", "event_id": "$kept", "key": "👍",
            },
        }),
        Value::Null,
    );
    add(
        "$undone-vote",
        BOB,
        "org.matrix.msc3381.poll.response",
        json!({
            "org.matrix.msc3381.poll.response": { "answers": ["no"] },
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$poll" },
        }),
        Value::Null,
    );
    add(
        "$undone-end",
        BOB,
        "org.matrix.msc3381.poll.end",
        json!({
            "org.matrix.msc3381.poll.end": {}, "org.matrix.msc1767.text": "over",
            "m.relates_to": { "rel_type": "m.reference", "event_id": "$open-poll" },
        }),
        Value::Null,
    );

    // Each of these once more in both ways of being deleted: long ago, so that the
    // server has nothing of it, and while we had it.
    let rules = RoomVersionId::V11.rules().unwrap();
    let mut all = Vec::new();
    for event in &events {
        let id = event["event_id"].as_str().unwrap();
        if event["type"] == "m.room.redaction" || id == "$gone" || id == "$removed" {
            continue;
        }
        for way in ["before", "here"] {
            let mut event = event.clone();
            event["event_id"] = json!(format!("{id}-{way}"));
            let mut by = json!({
                "type": "m.room.redaction", "event_id": format!("{id}-{way}-by"),
                "sender": ALICE, "origin_server_ts": AT + 90_000,
            });
            (by["content"], _) = redaction(&format!("{id}-{way}"), "off  topic\n\u{202e}");
            by["redacts"] = event["event_id"].clone();
            if way == "here" {
                all.extend([event, by]);
                continue;
            }
            let deleted = apply_redaction(
                &serde_json::from_value(event).unwrap(),
                &serde_json::from_value(by).unwrap(),
                &rules.redaction,
            );
            all.push(
                deleted
                    .unwrap()
                    .deserialize_as_unchecked::<Value>()
                    .unwrap(),
            );
        }
    }
    events.retain(|event| !event["event_id"].as_str().unwrap().starts_with("$undone"));
    all.append(&mut events);

    // Without what only the timeline knows: its own name for the item, a doubt about
    // the sender, who has read it, and whether a poll can still be changed.
    let carried = |message: &Message| {
        let mut message = message.clone();
        message.id.clear();
        message.shield = None;
        message.read_by = Default::default();
        if let Some(poll) = &mut message.poll {
            poll.editable = false;
        }
        whole(&message)
    };
    let (chat, [told, kept]) = both_ways(all, carried).await;
    assert!(chat.len() >= 150, "{}", chat.len());
    let by_event = |messages: &[Message]| -> BTreeMap<String, String> {
        let event = |message: &Message| message.event_id().unwrap().to_owned();
        messages.iter().map(|m| (event(m), carried(m))).collect()
    };
    // The events of which something else is said than in the chat, or that only one has.
    let differ = |found: &[Message]| -> Vec<String> {
        let (found, chat) = (by_event(found), by_event(&chat));
        let all: BTreeSet<_> = found.keys().chain(chat.keys()).collect();
        let other = all.into_iter().filter(|id| found.get(*id) != chat.get(*id));
        other
            .inspect(|id| {
                println!(
                    "{id}\n  events: {:?}\n  chat: {:?}",
                    found.get(*id),
                    chat.get(*id)
                );
            })
            .cloned()
            .collect()
    };
    assert_eq!(differ(&kept), [""; 0]);
    // Still said otherwise where the events hold both what was deleted, whole, and its
    // deletion, which a server does not tell so (what it has deleted comes empty): of what
    // has no line of its own or cannot be read, the chat has a line "Message deleted" then,
    // and a poll whose end was deleted is open again.
    assert_eq!(
        differ(&told),
        [
            "$broken-here",
            "$edit-here",
            "$open-poll",
            "$other-kind-here",
            "$strange-here",
            "$undone-edit-here",
            "$undone-end-here",
            "$undone-vote-here",
            "$unheard-of-here",
            "$vote-here",
        ]
    );
    let before_us = of_event(&told, "$before").utd;
    assert_eq!(before_us, Some(UtdWhy::SentBeforeJoin));
    // They stand in one order.
    let order = |messages: &[Message]| -> Vec<Option<String>> {
        let events = messages.iter().map(|m| m.event_id().map(str::to_owned));
        events.collect()
    };
    assert_eq!(order(&kept), order(&chat));
}

/// A video has the same file and the same picture whichever way its message is made:
/// from the timeline, as the chat shows it, or from its events alone, as the gallery's
/// walk finds it. The type its sender states goes with it, cleaned and cut, and so does
/// a bridge's word that it is a GIF. That word is the one of the message as it was
/// first sent; type, size and picture are those of the edit that counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_video_is_the_same_in_the_chat_and_from_its_events_alone() {
    use serde_json::{Value, json};

    use crate::collect::tests::AT;
    use crate::matrix::rooms::reuse::whole;
    use crate::model::MediaKind;

    /// A video that is sent, and what comes of it.
    struct Case<'a> {
        id: &'a str,
        sent: Value,
        /// The edit of it, and whether the server sends that along with the message.
        edit: Option<(Value, bool)>,
        mime: Option<&'a str>,
        gif_loop: bool,
        picture: bool,
    }

    const MP4: Option<&str> = Some("video/mp4");
    let video = |name: &str, info: Value| {
        json!({
            "msgtype": "m.video",
            "body": name,
            "url": format!("mxc://localhost/{name}"),
            "info": info,
        })
    };
    let full = json!({
        "mimetype": "video/mp4", "size": 4_000_000, "duration": 90_000,
        "w": 640, "h": 360, "xyz.amorgan.blurhash": "LEHV6nWB2yk8pyo0adR*.7kCMdnj",
        "thumbnail_url": "mxc://localhost/still",
        "thumbnail_info": { "mimetype": "image/jpeg", "size": 900, "w": 320, "h": 180 },
    });
    let gif = json!({ "mimetype": "video/mp4", "fi.mau.gif": true });
    let mut flag_in_content = video("content", json!({ "mimetype": "video/mp4" }));
    flag_in_content["fi.mau.gif"] = json!(true);
    let mut bare = video("bare", Value::Null);
    bare.as_object_mut().unwrap().remove("info");
    let mut captioned = video("captioned", full.clone());
    captioned["body"] = json!("look at this");
    captioned["filename"] = json!("captioned.mp4");
    let nasty = format!("video/mp4\u{1b}[31m;\u{202e}{}", "x".repeat(500));
    let cleaned = format!("video/mp4[31m;{}", "x".repeat(86));
    let plain = |id, sent, mime, gif_loop, picture| Case {
        id,
        sent,
        edit: None,
        mime,
        gif_loop,
        picture,
    };
    let cases = [
        plain("$plain", video("plain", full.clone()), MP4, false, true),
        plain("$captioned", captioned, MP4, false, true),
        plain("$gif", video("info", gif.clone()), MP4, true, false),
        plain("$gif-in-content", flag_in_content, MP4, true, false),
        plain("$bare", bare, None, false, false),
        plain(
            "$nasty",
            video("nasty", json!({ "mimetype": nasty, "fi.mau.gif": "true" })),
            Some(&cleaned),
            false,
            false,
        ),
        plain(
            "$no-type",
            video("no-type", json!({ "mimetype": "\u{1b}\u{202e}" })),
            None,
            false,
            false,
        ),
        Case {
            id: "$gif-edited",
            sent: video("first", gif.clone()),
            edit: Some((
                video(
                    "second",
                    json!({
                        "mimetype": "video/webm", "size": 7,
                        "thumbnail_url": "mxc://localhost/other",
                    }),
                ),
                false,
            )),
            mime: Some("video/webm"),
            gif_loop: true,
            picture: true,
        },
        Case {
            id: "$edited-into-a-gif",
            sent: video("third", full),
            edit: Some((video("fourth", gif.clone()), false)),
            mime: MP4,
            gif_loop: false,
            picture: false,
        },
        Case {
            id: "$gif-edit-along",
            sent: video("fifth", gif),
            edit: Some((video("sixth", json!({ "mimetype": "video/webm" })), true)),
            mime: Some("video/webm"),
            gif_loop: true,
            picture: false,
        },
    ];

    let mut events = Vec::new();
    for (at, case) in (AT..).step_by(1000).zip(&cases) {
        let event = |id: &str, at: u64, content: &Value| {
            json!({
                "type": "m.room.message", "event_id": id, "sender": "@bob:localhost",
                "origin_server_ts": at, "content": content,
            })
        };
        let mut sent = event(case.id, at, &case.sent);
        let edit = case.edit.as_ref().map(|(new, along)| {
            let mut content = new.clone();
            content["m.new_content"] = new.clone();
            content["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": case.id });
            (
                event(&format!("{}-edit", case.id), at + 1, &content),
                *along,
            )
        });
        match edit {
            None => events.push(sent),
            Some((edit, true)) => {
                sent["unsigned"] = json!({ "m.relations": { "m.replace": edit } });
                events.push(sent);
            }
            Some((edit, false)) => events.extend([sent, edit]),
        }
    }

    // What a message says and carries, without what only the timeline knows.
    let carried = |message: &Message| {
        whole(&Message {
            body: message.body.clone(),
            edited: message.edited,
            kind: message.kind,
            file: message.file.clone(),
            image: message.image.clone(),
            ..Message::default()
        })
    };
    let (chat, [found, _]) = both_ways(events, carried).await;
    assert_eq!(found.len(), cases.len());
    for case in &cases {
        let id = case.id;
        let (chat, found) = (of_event(&chat, id), of_event(&found, id));
        for (way, message) in [("the chat", chat), ("the events", found)] {
            let file = message.file.as_ref().expect("a file");
            assert_eq!(file.kind, MediaKind::Video, "{id}, {way}");
            assert_eq!(file.mime.as_deref(), case.mime, "{id}, {way}");
            assert_eq!(file.gif_loop, case.gif_loop, "{id}, {way}");
            assert_eq!(message.image.is_some(), case.picture, "{id}, {way}");
        }
        assert_eq!(carried(found), carried(chat), "{id}");
    }
}
