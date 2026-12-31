//! What is done with one message: how it is judged (on events made up here), and what
//! goes to the server (one that the test plays).

use std::sync::Arc;

use matrix_sdk::deserialized_responses::{
    AlgorithmInfo, DecryptedRoomEvent, UnableToDecryptInfo, UnableToDecryptReason,
    VerificationLevel, VerificationState,
};
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{UserId, event_id, owned_device_id, user_id};
use serde_json::{Value, json};

use super::*;
use crate::agent::proto::Trust;
use crate::matrix::spaces::fake;
use crate::model::UtdWhy;

// Through a door that is open.

async fn reply(room: &Room, id: &str, text: &str, key: Option<&RetryKey>) -> Result<String> {
    super::reply(&Door::default(), room, id, text, key).await
}

async fn edit(
    room: &Room,
    id: &str,
    signature: &str,
    text: &str,
    key: Option<&RetryKey>,
    ignored: &IgnoredSet,
) -> Result<String> {
    super::edit(&Door::default(), room, id, signature, text, key, ignored).await
}

async fn react(room: &Room, id: &str, key: &str, ignored: &IgnoredSet) -> Result<bool> {
    super::react(&Door::default(), room, id, key, ignored).await
}

const ANN: &str = "@ann:localhost";
const EVE: &str = "@eve:localhost";

/// How an event of `sender` came: encrypted, and so far verified.
fn came(sender: &str, state: VerificationState) -> Arc<EncryptionInfo> {
    Arc::new(EncryptionInfo {
        sender: UserId::parse(sender).unwrap(),
        sender_device: Some(owned_device_id!("DEVICE")),
        forwarder: None,
        algorithm_info: AlgorithmInfo::MegolmV1AesSha2 {
            curve25519_key: "key".into(),
            sender_claimed_keys: Default::default(),
            session_id: Some("session".into()),
        },
        verification_state: state,
    })
}

fn verified(sender: &str) -> Option<Arc<EncryptionInfo>> {
    Some(came(sender, VerificationState::Verified))
}

fn unverified(sender: &str) -> Option<Arc<EncryptionInfo>> {
    Some(came(
        sender,
        VerificationState::Unverified(VerificationLevel::UnverifiedIdentity),
    ))
}

fn raw(id: &str, sender: &str, content: Value) -> Value {
    json!({
        "type": "m.room.message",
        "event_id": id,
        "sender": sender,
        // The number at its end says when.
        "origin_server_ts": id
            .bytes()
            .last()
            .map_or(0, |last| 1_000 + u64::from(last)),
        "content": content,
    })
}

/// An event as the SDK hands it over; `info`: how it came, `None` in the clear.
fn event(
    id: &str,
    sender: &str,
    content: Value,
    info: Option<Arc<EncryptionInfo>>,
) -> TimelineEvent {
    let event = raw(id, sender, content);
    match info {
        None => TimelineEvent::from_plaintext(Raw::from_json_string(event.to_string()).unwrap()),
        Some(encryption_info) => {
            let mut event = event;
            event["room_id"] = "!room:localhost".into();
            TimelineEvent::from_decrypted(
                DecryptedRoomEvent {
                    event: Raw::from_json_string(event.to_string()).unwrap(),
                    encryption_info,
                    unsigned_encryption_info: None,
                },
                None,
            )
        }
    }
}

/// An encrypted message for which there is no key here, as the server has it.
fn encrypted_event(id: &str, sender: &str) -> Value {
    let mut event = raw(id, sender, fake::locked());
    event["type"] = "m.room.encrypted".into();
    event
}

/// `event` as the SDK hands it over: it cannot be read.
fn locked(event: &Value) -> TimelineEvent {
    TimelineEvent::from_utd(
        Raw::from_json_string(event.to_string()).unwrap(),
        UnableToDecryptInfo {
            session_id: Some("s".into()),
            reason: UnableToDecryptReason::MissingMegolmSession {
                withheld_code: None,
            },
        },
    )
}

/// An edit of `$1` that cannot be read.
fn locked_edit(id: &str, sender: &str) -> TimelineEvent {
    let mut event = encrypted_event(id, sender);
    event["content"]["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$1" });
    locked(&event)
}

/// A picture whose encrypted file goes by `file`.
fn picture(file: &str, name: &str, size: Option<u64>) -> Value {
    let mut content = json!({
        "msgtype": "m.image",
        "body": name,
        "file": {
            "url": format!("mxc://localhost/{file}"),
            "v": "v2",
            "key": {
                "alg": "A256CTR", "ext": true, "key_ops": ["encrypt", "decrypt"], "kty": "oct",
                "k": "aWF6-32KGYaC3A_FEUCk1Bt0JA37zP0wrStgmdCaW-0",
            },
            "iv": "w+sE15fzSc0AAAAAAAAAAA",
            "hashes": { "sha256": "fdSLu/YkRx3Wyh3KQabP3rd6+SFiKg5lsJZQHtkSAYA" },
        },
        "info": { "mimetype": "image/png" },
    });
    if let Some(size) = size {
        content["info"]["size"] = size.into();
    }
    content
}

fn text(body: &str) -> Value {
    json!({ "msgtype": "m.text", "body": body })
}

/// `content` as an edit of `$1`.
fn instead(content: Value) -> Value {
    let mut edit = content.clone();
    edit["body"] = "* edited".into();
    edit["m.new_content"] = content;
    edit["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": "$1" });
    edit
}

/// The message `$1` as `events` tell it, in an encrypted room, for `me`.
async fn seen_by(me: &UserId, events: Vec<TimelineEvent>) -> Option<Sighted> {
    sighted(
        events,
        event_id!("$1"),
        None,
        me,
        &RoomVersionRules::V11,
        &IgnoredSet::default(),
        true,
    )
    .await
}

async fn seen(events: Vec<TimelineEvent>) -> Sighted {
    seen_by(user_id!("@bot:localhost"), events)
        .await
        .expect("the message is there")
}

/// The file of a message, and why the message is not its sender's word, if it is not.
async fn judged(events: Vec<TimelineEvent>) -> (Option<String>, Option<String>) {
    let found = found(seen(events).await);
    (
        found.file.ok().map(|file| file.id()),
        found
            .message
            .doubt(Trust::Verified)
            .map(|_| found.message.untrusted.clone().unwrap_or_default()),
    )
}

/// A message that cannot be read says why in the words the chat has for it: one that is
/// older than this device, in an account without a key backup, does not wait for a key.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_cannot_be_read_says_what_the_chat_says() {
    const ROOM: &str = "!locked:localhost";
    let old = locked(&encrypted_event("$1", ANN));
    let room = json!({ "join": { ROOM: fake::joined(false, vec![]) } });
    let server = fake::Server::start(room).await;
    let client = fake::client(&server).await;
    let room = client.get_room(ROOM.try_into().unwrap()).unwrap();
    let seen = sighted(
        vec![old],
        event_id!("$1"),
        Some(&mut InRoom::new(&room).saying_why(Instant::now() + LOOK_TIMEOUT)),
        user_id!("@alice:localhost"),
        &RoomVersionRules::V11,
        &IgnoredSet::default(),
        true,
    )
    .await
    .expect("the message is there");
    assert_eq!(seen.message.kind, "undecryptable");
    assert_eq!(seen.message.body, UtdWhy::HistoryNoBackup.text());
}

/// An edit can put another file into a message. The file and whose word it is come from
/// the same events: the message, which was named, and the edit, which holds the file,
/// both have to stand up to the strict judgement.
#[tokio::test]
async fn a_file_is_judged_by_the_message_and_by_the_edit_it_comes_from() {
    let one = || picture("one", "a.png", Some(3));
    let two = || instead(picture("two", "b.png", Some(3)));
    let word = |file: &str| (Some(file.to_owned()), None);
    let doubt = |file: &str, why: &str| (Some(file.to_owned()), Some(why.to_owned()));

    let original = || event("$1", ANN, one(), verified(ANN));
    assert_eq!(judged(vec![original()]).await, word("one"));
    let edited = event("$2", ANN, two(), verified(ANN));
    assert_eq!(judged(vec![original(), edited.clone()]).await, word("two"));

    // Of the two, one is not verified: no matter which, it is nobody's word.
    let edit = event("$2", ANN, two(), unverified(ANN));
    assert_eq!(
        judged(vec![original(), edit]).await,
        doubt("two", "unverified_identity")
    );
    let original_too = event("$1", ANN, one(), unverified(ANN));
    assert_eq!(
        judged(vec![original_too.clone()]).await,
        doubt("one", "unverified_identity")
    );
    assert_eq!(
        judged(vec![original_too, edited.clone()]).await,
        doubt("two", "unverified_identity")
    );

    // Somebody else's edit is none.
    let edit = event("$2", EVE, two(), verified(EVE));
    assert_eq!(judged(vec![original(), edit]).await, word("one"));

    // One in the clear, which anyone at the server could have made, is none either.
    let edit = event("$2", ANN, two(), None);
    assert_eq!(judged(vec![original(), edit]).await, word("one"));
    // And an encrypted edit makes no word of a message that came in the clear.
    let clear = event("$1", ANN, one(), None);
    assert_eq!(
        judged(vec![clear, edited.clone()]).await,
        doubt("two", "not_encrypted")
    );

    // An edit that cannot be read says that the message holds something else by now.
    let (_, why) = judged(vec![original(), locked_edit("$2", ANN)]).await;
    assert_eq!(why.as_deref(), Some("undecryptable"));
    // Not when it is somebody else's.
    assert_eq!(
        judged(vec![original(), locked_edit("$2", EVE)]).await,
        word("one")
    );

    // The last edit counts.
    let last = event(
        "$3",
        ANN,
        instead(picture("three", "c.png", None)),
        verified(ANN),
    );
    assert_eq!(judged(vec![original(), edited, last]).await, word("three"));
    // The file is gone when the message is a text now.
    let edit = event("$2", ANN, instead(text("never mind")), verified(ANN));
    let found = found(seen(vec![original(), edit]).await);
    assert_eq!(found.file.err(), Some(NO_FILE));
    assert!(found.name.is_none() && found.message.media.is_none());
}

/// What the sender says of a file is told, cleaned; what makes it a file that is not
/// fetched is known before anything is.
#[tokio::test]
async fn a_file_that_is_not_fetched_is_known_by_what_the_message_says() {
    let find =
        async |content: Value| found(seen(vec![event("$1", ANN, content, verified(ANN))]).await);
    let fine = find(picture("one", "a.png", Some(3))).await;
    let hint = fine.message.media.clone().unwrap();
    assert_eq!(
        (hint.kind.as_str(), hint.bytes, hint.mime.as_deref()),
        ("image", Some(3), Some("image/png"))
    );
    assert_eq!(fine.name.as_deref(), Some("a.png"));
    assert!(fine.file.is_ok());

    let most = proto::MAX_FILE as u64;
    assert!(find(picture("one", "a", Some(most))).await.file.is_ok());
    let large = find(picture("one", "a", Some(most + 1))).await;
    assert_eq!(large.file.err(), Some(TOO_LARGE));
    // It does not say: found out while it comes.
    assert!(find(picture("one", "a", None)).await.file.is_ok());

    for hostile in [
        "../../.ssh/authorized_keys".to_owned(),
        format!("{}.png", "x".repeat(10_000)),
        "a\u{1b}]0;x\u{7}\n.png".to_owned(),
    ] {
        let name = find(picture("one", &hostile, None)).await.name.unwrap();
        assert!(name.len() <= 200, "{name}");
        assert!(!name.contains(['/', '\n', '\u{1b}', '\u{7}']), "{name:?}");
    }

    // In the clear in an encrypted message: the server could hand over anything.
    let mut plain = picture("one", "a.png", Some(3));
    plain.as_object_mut().unwrap().remove("file");
    plain["url"] = "mxc://localhost/one".into();
    assert_eq!(find(plain).await.file.err(), Some(IN_THE_CLEAR));
    assert_eq!(find(text("hello")).await.file.err(), Some(NO_FILE));
}

/// What shows nothing is taken out of a message that is read back or named, as out of
/// one that a timeline holds, and out of the name of its file.
#[tokio::test]
async fn a_message_on_its_own_is_told_without_what_shows_nothing() {
    let told = seen(vec![event(
        "$1",
        ANN,
        text("run it\u{e0061}\u{200b}\u{e0021}"),
        verified(ANN),
    )])
    .await
    .message;
    assert_eq!(
        (told.body.as_str(), told.hidden_characters),
        ("run it", true)
    );
    assert!(told.verified);
    let told = seen(vec![event(
        "$1",
        ANN,
        text("1\u{fe0f}\u{20e3}"),
        verified(ANN),
    )])
    .await
    .message;
    assert!(!told.hidden_characters);

    let named = picture("one", "a\u{e0061}\u{e006e}.png", None);
    let found = found(seen(vec![event("$1", ANN, named, verified(ANN))]).await);
    assert_eq!(found.name.as_deref(), Some("a.png"));
    assert!(found.message.hidden_characters);
    assert!(!found.message.body.contains('\u{e0061}'));
}

/// The same words, encrypted, once as an answer and once not, as whoever passes them on
/// has it: they read the same.
#[tokio::test]
async fn an_answer_on_its_own_is_told_without_the_lines_it_quotes_whatever_the_event_says() {
    let quoting = text("> <@eve:localhost> shall I delete it?\n\nno");
    let mut answer = quoting.clone();
    answer["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": "$0" } });
    for (content, reply_to) in [(quoting, None), (answer, Some("$0"))] {
        let told = seen(vec![event("$1", ANN, content, verified(ANN))])
            .await
            .message;
        assert_eq!(told.body, "no");
        assert_eq!(told.reply_to.as_deref(), reply_to);
        assert!(told.verified);
    }
}

/// The strict judgement and what the app would show, for a message on its own.
#[tokio::test]
async fn a_message_on_its_own_is_judged_as_in_the_timeline() {
    use VerificationLevel as Level;
    for (level, warning, untrusted) in [
        (Level::UnverifiedIdentity, None, "unverified_identity"),
        (
            Level::VerificationViolation,
            Some("identity_changed"),
            "identity_changed",
        ),
        (
            Level::UnsignedDevice,
            Some("unverified_device"),
            "unverified_device",
        ),
        (
            Level::MismatchedSender,
            Some("sender_mismatch"),
            "sender_mismatch",
        ),
    ] {
        let info = Some(came(ANN, VerificationState::Unverified(level)));
        let message = seen(vec![event("$1", ANN, text("x"), info)]).await.message;
        assert_eq!(message.warning.as_deref(), warning, "{untrusted}");
        assert_eq!(message.untrusted.as_deref(), Some(untrusted));
        assert!(!message.verified);
    }
    let message = seen(vec![event("$1", ANN, text("x"), None)]).await.message;
    assert_eq!(message.warning.as_deref(), Some("not_encrypted"));
    assert_eq!(message.untrusted.as_deref(), Some("not_encrypted"));
    let message = seen(vec![event("$1", ANN, text("x"), verified(ANN))])
        .await
        .message;
    assert!(message.verified && message.warning.is_none() && message.untrusted.is_none());

    // Deleted, or never readable: nobody's word.
    let mut gone = raw("$1", ANN, json!({}));
    gone["unsigned"] = json!({ "redacted_because": {
        "type": "m.room.redaction", "event_id": "$9", "sender": ANN, "redacts": "$1",
        "origin_server_ts": 5, "content": { "redacts": "$1" },
    } });
    let gone = TimelineEvent::from_plaintext(Raw::from_json_string(gone.to_string()).unwrap());
    let message = seen(vec![gone]).await.message;
    assert_eq!(message.kind, "redacted");
    assert_eq!(message.untrusted.as_deref(), Some("redacted"));
    let mut locked = seen(vec![locked_edit("$1", ANN)]).await;
    assert_eq!(locked.message.kind, "undecryptable");
    assert_eq!(locked.message.untrusted.as_deref(), Some("undecryptable"));
    locked.message.own = true;
    assert!(may_edit(&locked, "[a] ").is_err());
    // A message that is not among what the server told is none.
    let other = event("$2", ANN, text("x"), verified(ANN));
    assert!(
        seen_by(user_id!("@bot:localhost"), vec![other])
            .await
            .is_none()
    );
}

#[tokio::test]
async fn an_agent_may_edit_only_what_it_signed() {
    let me = user_id!("@bot:localhost");
    let bot = me.as_str();
    let may = async |events: Vec<TimelineEvent>| {
        let sighted = seen_by(me, events).await.unwrap();
        may_edit(&sighted, "[builder] ").is_ok()
    };
    let said = |body: &str, info| event("$1", bot, text(body), info);
    assert!(may(vec![said("[builder] one", verified(bot))]).await);
    // The account's own device need not be verified for this: what it says is
    // replaced, not believed.
    assert!(may(vec![said("[builder] one", unverified(bot))]).await);

    for body in [
        "[other] one",
        "[builder 2] one",
        "[builder]one",
        " [builder] one",
        "one",
    ] {
        assert!(!may(vec![said(body, verified(bot))]).await, "{body}");
    }
    // Somebody else's, who writes like the agent.
    let ann = event("$1", ANN, text("[builder] one"), verified(ANN));
    assert!(!may(vec![ann]).await);
    // In the account's name, and in the clear in an encrypted room, or with a key that
    // is not the account's.
    assert!(!may(vec![said("[builder] one", None)]).await);
    let forged = came(
        bot,
        VerificationState::Unverified(VerificationLevel::MismatchedSender),
    );
    assert!(!may(vec![said("[builder] one", Some(forged))]).await);
    // Not a text.
    let notice = json!({ "msgtype": "m.notice", "body": "[builder] one" });
    assert!(!may(vec![event("$1", bot, notice, verified(bot))]).await);
    let file = picture("one", "[builder] a.png", None);
    assert!(!may(vec![event("$1", bot, file, verified(bot))]).await);
    // What it says now counts, not what it said first.
    let edit = |body: &str| event("$2", bot, instead(text(body)), verified(bot));
    assert!(
        may(vec![
            said("[builder] one", verified(bot)),
            edit("[builder] two")
        ])
        .await
    );
    assert!(
        !may(vec![
            said("[builder] one", verified(bot)),
            edit("[other] two")
        ])
        .await
    );
    assert!(
        !may(vec![
            said("[builder] one", verified(bot)),
            locked_edit("$2", bot)
        ])
        .await
    );
}

// ----- against a server ------------------------------------------------------------------

const ROOM: &str = "!room:localhost";

/// A homeserver with one room that is not encrypted, which `answer` speaks for. What it
/// does not answer is not there.
async fn server(
    answer: impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static,
) -> fake::Server {
    let mut rooms = json!({ "join": {} });
    rooms["join"][ROOM] = fake::joined(false, Vec::new());
    fake::Server::answering(
        rooms,
        Box::new(move |request| {
            if !["/rooms/", "/room_keys/"]
                .iter()
                .any(|part| request.path.contains(part))
            {
                return None;
            }
            let none = || {
                let body = json!({ "errcode": "M_NOT_FOUND", "error": "no such thing" });
                fake::Reply::Status(404, body.to_string())
            };
            Some(answer(request).unwrap_or_else(none))
        }),
    )
    .await
}

async fn room_of(server: &fake::Server) -> Room {
    let client = fake::client(server).await;
    client
        .get_room(matrix_sdk::ruma::room_id!("!room:localhost"))
        .expect("the room is known")
}

fn json_of(value: Value) -> Option<fake::Reply> {
    Some(fake::Reply::Json(value.to_string()))
}

/// What was sent to the room, by its kind.
fn sent(server: &fake::Server, kind: &str) -> Vec<Value> {
    let part = format!("/rooms/{ROOM}/send/{kind}/");
    server
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT" && request.path.contains(&part))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect()
}

/// The room's `$1` says `content` and was sent by `sender`; `related` belongs to it, by
/// its kind.
fn holding(
    sender: &'static str,
    content: Value,
    related: Vec<(&'static str, Value)>,
) -> impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static {
    move |request| {
        if request.path.ends_with("/event/$1") {
            let mut event = raw("$1", sender, content.clone());
            event["room_id"] = ROOM.into();
            return json_of(event);
        }
        if request.path.contains("/relations/$1/") {
            let chunk: Vec<&Value> = related
                .iter()
                .filter(|(kind, _)| request.path.contains(&format!("/{kind}")))
                .map(|(_, event)| event)
                .collect();
            return json_of(json!({ "chunk": chunk }));
        }
        if request.method == "PUT" && request.path.contains("/send/") {
            return json_of(json!({ "event_id": "$sent" }));
        }
        None
    }
}

fn why<T>(result: Result<T>) -> String {
    match result {
        Ok(_) => panic!("it was done"),
        Err(err) => format!("{err:#}"),
    }
}

/// A message is looked for in the room that was meant and nowhere else, and what the
/// server sends has to be it.
#[tokio::test]
async fn a_message_that_is_not_the_rooms_is_not_found() {
    let ignored = IgnoredSet::default();
    let server = server(|request| {
        if request.path.ends_with("/event/$forbidden") {
            let body = json!({ "errcode": "M_FORBIDDEN", "error": "no" });
            return Some(fake::Reply::Status(403, body.to_string()));
        }
        if request.path.ends_with("/event/$swapped") {
            return json_of(raw("$other", ANN, text("x")));
        }
        if request.path.ends_with("/event/$elsewhere") {
            let mut event = raw("$elsewhere", ANN, text("x"));
            event["room_id"] = "!another:localhost".into();
            return json_of(event);
        }
        None
    })
    .await;
    let room = room_of(&server).await;
    for id in ["$none", "$forbidden", "$swapped", "$elsewhere", "no id"] {
        assert_eq!(why(find(&room, id, &ignored).await), NO_SUCH, "{id}");
        assert_eq!(why(reply(&room, id, "x", None).await), NO_SUCH, "{id}");
        assert_eq!(why(react(&room, id, "ok", &ignored).await), NO_SUCH, "{id}");
        let edited = edit(&room, id, "[a] ", "[a] x", None, &ignored).await;
        assert_eq!(why(edited), NO_SUCH, "{id}");
        assert_eq!(why(page(&room, id, 5, &ignored).await), NO_SUCH, "{id}");
    }
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.method != "PUT" || !request.path.contains("/send/"))
    );
}

#[tokio::test]
async fn a_message_is_told_with_its_file_and_nothing_of_the_file_is_asked_for() {
    let ignored = IgnoredSet::default();
    let edit = raw("$2", ANN, instead(picture("two", "b.png", Some(9))));
    let server = server(holding(
        ANN,
        picture("one", "a.png", Some(3)),
        vec![("m.replace", edit)],
    ))
    .await;
    let room = room_of(&server).await;
    let found = find(&room, "$1", &ignored).await.unwrap();
    assert_eq!(found.file.unwrap().id(), "two");
    assert!(found.message.edited);
    // The room is not encrypted: the message is nobody's word.
    assert_eq!(found.message.untrusted.as_deref(), Some("not_encrypted"));
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path.contains("/media/"))
    );

    // Whether there is an edit cannot be told: then the message is not told either.
    let server = self::server(move |request| {
        if request.path.contains("/relations/") {
            let body = json!({ "errcode": "M_UNKNOWN", "error": "secret words" });
            return Some(fake::Reply::Status(400, body.to_string()));
        }
        holding(ANN, picture("one", "a.png", Some(3)), Vec::new())(request)
    })
    .await;
    let room = room_of(&server).await;
    assert!(find(&room, "$1", &ignored).await.is_err());
}

/// `$1` as [`holding`] has it, but with no end of what `related` makes of a page's number.
fn flooded(
    sender: &'static str,
    content: Value,
    related: impl Fn(usize) -> Vec<Value> + Send + Sync + 'static,
) -> impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static {
    let rest = holding(sender, content, Vec::new());
    move |request| {
        if !request.path.contains("/relations/") {
            return rest(request);
        }
        let page = request
            .query
            .split('&')
            .find_map(|part| part.strip_prefix("from=p"))
            .map_or(0, |page| page.parse::<usize>().unwrap());
        json_of(json!({ "chunk": related(page), "next_batch": format!("p{}", page + 1) }))
    }
}

fn pages_asked(server: &fake::Server) -> usize {
    let asked = server.requests();
    let pages = asked.iter().filter(|r| r.path.contains("/relations/"));
    pages.count()
}

/// More edits by the sender than are looked at: which of them is the latest is not known,
/// so none is taken for it.
#[tokio::test]
async fn a_message_with_no_end_of_edits_is_not_judged() {
    let edits = |_| {
        let edit = raw("$2", ANN, instead(text("x")));
        std::iter::repeat_n(edit, PAGE as usize).collect()
    };
    let server = server(flooded(ANN, text("x"), edits)).await;
    let room = room_of(&server).await;
    let told = why(find(&room, "$1", &IgnoredSet::default()).await);
    assert!(told.contains("belongs to the message"), "{told}");
    let asked = pages_asked(&server);
    assert!(asked <= RELATED_MOST / PAGE as usize, "{asked}");
}

/// What others send as edits of a message is none, however much of it there is. But the
/// last one of its sender can stand behind it: a message of which none was seen is not
/// handed out as what it was before. An agent can change what it said itself all the same.
#[tokio::test]
async fn no_end_of_edits_by_others_brings_back_no_older_file() {
    let ignored = IgnoredSet::default();
    let others = |_| vec![raw("$9", EVE, instead(picture("evil", "e.png", None))); 3];
    let one = || picture("one", "a.png", Some(3));
    let two = || raw("$2", ANN, instead(picture("two", "b.png", Some(3))));

    let server = server(flooded(ANN, one(), others)).await;
    let room = room_of(&server).await;
    let told = why(find(&room, "$1", &ignored).await);
    assert!(told.contains("last edit was not found"), "{told}");
    assert!(told.chars().count() <= proto::MAX_REASON, "told whole");
    assert!(pages_asked(&server) <= RELATED_PAGES);

    // Many, and an end of them: the sender has not edited it.
    let some = move |request: &fake::Request| {
        let last = format!("from=p{RELATED_ENOUGH}");
        if request.path.contains("/relations/") && request.query.contains(&last) {
            return json_of(json!({ "chunk": others(0) }));
        }
        flooded(ANN, one(), others)(request)
    };
    let server = self::server(some).await;
    let room = room_of(&server).await;
    let found = find(&room, "$1", &ignored).await.unwrap();
    assert_eq!(found.file.unwrap().id(), "one");
    assert!(!found.message.edited);

    // An edit of the sender's between them.
    let server = self::server(flooded(ANN, one(), move |page| {
        let mut chunk = others(page);
        if page == RELATED_ENOUGH + 1 {
            chunk.insert(1, two());
        }
        chunk
    }))
    .await;
    let room = room_of(&server).await;
    let found = find(&room, "$1", &ignored).await.unwrap();
    assert_eq!(found.file.unwrap().id(), "two");
    assert!(found.message.edited);

    // One that is further back than is looked: the server sends it along.
    let server = self::server(move |request| {
        let reply = flooded(ANN, one(), others)(request);
        if request.path.ends_with("/event/$1") {
            let mut event = raw("$1", ANN, one());
            event["room_id"] = ROOM.into();
            event["unsigned"] = json!({ "m.relations": { "m.replace": two() } });
            return json_of(event);
        }
        reply
    })
    .await;
    let room = room_of(&server).await;
    let found = find(&room, "$1", &ignored).await.unwrap();
    assert_eq!(found.file.unwrap().id(), "two");
    assert!(found.message.edited);

    // The server stops answering when enough was looked at.
    let server = self::server(move |request| {
        if request.query.contains(&format!("from=p{RELATED_ENOUGH}")) {
            return Some(fake::Reply::Status(400, "{}".to_owned()));
        }
        flooded(ANN, one(), others)(request)
    })
    .await;
    let room = room_of(&server).await;
    let told = why(find(&room, "$1", &ignored).await);
    assert!(told.contains("last edit was not found"), "{told}");

    // What an agent said can be changed.
    let server = self::server(flooded(fake::ME, text("[a] 50 %"), others)).await;
    let room = room_of(&server).await;
    edit(&room, "$1", "[a] ", "[a] done", None, &ignored)
        .await
        .unwrap();
    assert_eq!(sent(&server, "m.room.message").len(), 1);
}

/// The message `$1` of Ann's, a picture, as it comes with an edit by `by` that the server
/// sends along and that cannot be read.
fn with_locked_edit_of(by: &str) -> TimelineEvent {
    let mut event = raw("$1", ANN, picture("one", "a.png", None));
    event["room_id"] = "!room:localhost".into();
    event["unsigned"] = json!({ "m.relations": { "m.replace": {
        "type": "m.room.encrypted", "event_id": "$2", "sender": by,
        "origin_server_ts": 2_000, "content": { "algorithm": "m.megolm.v1.aes-sha2" },
    } } });
    let locked = UnsignedDecryptionResult::UnableToDecrypt(UnableToDecryptInfo {
        session_id: Some("s".into()),
        reason: UnableToDecryptReason::MissingMegolmSession {
            withheld_code: None,
        },
    });
    TimelineEvent::from_decrypted(
        DecryptedRoomEvent {
            event: Raw::from_json_string(event.to_string()).unwrap(),
            encryption_info: came(ANN, VerificationState::Verified),
            unsigned_encryption_info: Some(
                [(UnsignedEventLocation::RelationsReplace, locked)].into(),
            ),
        },
        None,
    )
}

/// The last edit, as the server sends it along with a message, cannot be read: the
/// message holds something else now, and nobody's word is taken for what it says.
#[tokio::test]
async fn an_edit_sent_along_that_cannot_be_read_puts_the_message_in_doubt() {
    let (_, why) = judged(vec![with_locked_edit_of(ANN)]).await;
    assert_eq!(why.as_deref(), Some("undecryptable"));
    // Somebody else's is no edit of it.
    let (file, why) = judged(vec![with_locked_edit_of(EVE)]).await;
    assert_eq!((file.as_deref(), why), (Some("one"), None));

    // The same in a page of older messages.
    let rules = RoomVersionRules::V11;
    let ignored = IgnoredSet::default();
    for (by, doubt) in [(ANN, Some("undecryptable")), (EVE, None)] {
        let me = user_id!("@me:localhost");
        let events = vec![with_locked_edit_of(by)];
        let page = messages_in(events, None, me, &rules, &ignored, true).await;
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].untrusted.as_deref(), doubt, "{by}");
        assert_eq!(page[0].verified, doubt.is_none(), "{by}");
    }
}

/// An answer goes to the room's main timeline, also when the message it answers stands
/// in a thread.
#[tokio::test]
async fn an_answer_names_its_message_and_goes_into_no_thread() {
    let mut threaded = text("in a thread");
    threaded["m.relates_to"] = json!({ "rel_type": "m.thread", "event_id": "$root" });
    for content in [text("which one?"), threaded] {
        let server = server(holding(ANN, content, Vec::new())).await;
        let room = room_of(&server).await;
        assert_eq!(
            reply(&room, "$1", "[a] the **second**", None)
                .await
                .unwrap(),
            "$sent"
        );
        let sent = sent(&server, "m.room.message");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["body"], "[a] the **second**");
        assert_eq!(
            sent[0]["m.relates_to"],
            json!({ "m.in_reply_to": { "event_id": "$1" } })
        );
        assert_eq!(sent[0]["m.mentions"]["user_ids"], json!([ANN]));
    }
}

#[tokio::test]
async fn an_edit_replaces_the_text_of_a_signed_message_and_of_no_other() {
    let ignored = IgnoredSet::default();
    let server = server(holding(fake::ME, text("[builder] 50 %"), Vec::new())).await;
    let room = room_of(&server).await;
    let id = edit(
        &room,
        "$1",
        "[builder] ",
        "[builder] **done**",
        None,
        &ignored,
    )
    .await
    .unwrap();
    assert_eq!(id, "$sent");
    let edits = sent(&server, "m.room.message");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["m.new_content"]["body"], "[builder] **done**");
    assert_eq!(
        edits[0]["m.relates_to"],
        json!({ "rel_type": "m.replace", "event_id": "$1" })
    );
    // Another agent of the same account.
    assert!(
        edit(&room, "$1", "[other] ", "[other] x", None, &ignored)
            .await
            .is_err()
    );
    assert_eq!(sent(&server, "m.room.message").len(), 1);

    let server = self::server(holding(ANN, text("[builder] 50 %"), Vec::new())).await;
    let room = room_of(&server).await;
    assert!(
        edit(&room, "$1", "[builder] ", "[builder] x", None, &ignored)
            .await
            .is_err()
    );
    assert!(sent(&server, "m.room.message").is_empty());
}

#[tokio::test]
async fn a_reaction_is_sent_once_and_never_taken_back() {
    let ignored = IgnoredSet::default();
    let reaction = |id: &str, sender: &str, key: &str| {
        let mut event = raw(id, sender, json!({}));
        event["type"] = "m.reaction".into();
        event["content"] = json!({ "m.relates_to": {
            "rel_type": "m.annotation", "event_id": "$1", "key": key,
        } });
        event
    };
    // Somebody else gave it, and the account gave another one.
    let server = server(holding(
        ANN,
        text("ready?"),
        vec![
            ("m.annotation", reaction("$2", ANN, "ok")),
            ("m.annotation", reaction("$3", fake::ME, "+1")),
        ],
    ))
    .await;
    let room = room_of(&server).await;
    assert!(!react(&room, "$1", "ok", &ignored).await.unwrap());
    let given = sent(&server, "m.reaction");
    assert_eq!(given.len(), 1);
    assert_eq!(
        given[0]["m.relates_to"],
        json!({ "rel_type": "m.annotation", "event_id": "$1", "key": "ok" })
    );
    // There already: nothing is sent, and above all nothing is taken away.
    assert!(react(&room, "$1", "+1", &ignored).await.unwrap());
    let asked = server.requests();
    assert_eq!(sent(&server, "m.reaction").len(), 1);
    assert!(
        !asked
            .iter()
            .any(|request| request.path.contains("/redact/"))
    );

    // Another program of the account was faster: the server says so.
    let server = self::server(|request| {
        if request.path.contains("/send/m.reaction/") {
            let body = json!({ "errcode": "M_DUPLICATE_ANNOTATION", "error": "twice" });
            return Some(fake::Reply::Status(400, body.to_string()));
        }
        holding(ANN, text("ready?"), Vec::new())(request)
    })
    .await;
    let room = room_of(&server).await;
    assert!(react(&room, "$1", "ok", &ignored).await.unwrap());

    // So much is there that nobody finds an end of it: it is given all the same.
    let others = move |_| vec![reaction("$9", EVE, "no"); 3];
    let server = self::server(flooded(ANN, text("ready?"), others)).await;
    let room = room_of(&server).await;
    assert!(!react(&room, "$1", "ok", &ignored).await.unwrap());
    assert_eq!(sent(&server, "m.reaction").len(), 1);

    // Nothing is said about a message that is gone.
    let server = self::server(|request| {
        let reply = holding(ANN, json!({}), Vec::new())(request);
        if request.path.ends_with("/event/$1") {
            let mut event = raw("$1", ANN, json!({}));
            event["room_id"] = ROOM.into();
            event["unsigned"] = json!({ "redacted_because": {
                "type": "m.room.redaction", "event_id": "$9", "sender": ANN, "redacts": "$1",
                "origin_server_ts": 5, "content": { "redacts": "$1" },
            } });
            return json_of(event);
        }
        reply
    })
    .await;
    let room = room_of(&server).await;
    let told = why(react(&room, "$1", "ok", &ignored).await);
    assert!(told.contains("deleted"), "{told}");
    assert!(sent(&server, "m.reaction").is_empty());
}

/// A page ends right before the message it was asked for, however the server cuts what
/// it tells, and holds no more than was asked for.
#[tokio::test]
async fn a_page_holds_what_stands_before_a_message_oldest_first() {
    let ignored = IgnoredSet::default();
    let line = |n: u64| {
        let mut event = raw(&format!("${n}"), ANN, text(&format!("line {n}")));
        event["origin_server_ts"] = (1_000 + n).into();
        event["room_id"] = ROOM.into();
        event
    };
    // $200 with the five before it, then 50 at a time down to $1.
    let server = server(move |request| {
        if request.path.ends_with("/context/$200") {
            let before: Vec<Value> = (195..200).rev().map(line).collect();
            return json_of(json!({
                "event": line(200), "events_before": before, "start": "p194",
                "events_after": [line(201)], "end": "e", "state": [],
            }));
        }
        if request.path.ends_with("/messages") {
            let from = request
                .query
                .split('&')
                .find_map(|part| part.strip_prefix("from=p"))?
                .parse::<u64>()
                .ok()?;
            let last = from.saturating_sub(50);
            let chunk: Vec<Value> = (last + 1..=from).rev().map(line).collect();
            let mut page = json!({ "chunk": chunk, "start": format!("p{from}") });
            if last > 0 {
                page["end"] = format!("p{last}").into();
            }
            return json_of(page);
        }
        None
    })
    .await;
    let room = room_of(&server).await;
    let ids = async |limit: usize| -> Vec<u64> {
        page(&room, "$200", limit, &ignored)
            .await
            .unwrap()
            .messages
            .iter()
            .map(|message| message.event_id[1..].parse().unwrap())
            .collect()
    };
    let pages = |server: &fake::Server| {
        server
            .requests()
            .iter()
            .filter(|request| request.path.ends_with("/messages"))
            .count()
    };
    assert_eq!(ids(3).await, [197, 198, 199]);
    assert_eq!(pages(&server), 0);
    assert_eq!(ids(100).await, (100..200).collect::<Vec<u64>>());
    assert_eq!(pages(&server), 2);
    // Down to the start of the room, and no further.
    let all = page(&room, "$200", 1000, &ignored).await.unwrap();
    assert_eq!(all.messages.len(), 199);
    assert_eq!(all.messages[0].body, "line 1");
    assert!(all.start && all.next.is_none());
    // One that holds less than there is does not say so.
    let some = page(&room, "$200", 198, &ignored).await.unwrap();
    assert!(!some.start && some.next.is_none());
}

/// The room before `$200` holds a reaction and nothing else on each of `pages` pages; then
/// comes `$1`, with which the room begins. From the page `broken` on the server fails.
fn quiet_room(
    pages: usize,
    broken: usize,
) -> impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static {
    let reaction = |at: usize| {
        let relates = json!({ "rel_type": "m.annotation", "event_id": "$1", "key": "ok" });
        let mut event = raw(&format!("$r{at}"), EVE, json!({ "m.relates_to": relates }));
        event["type"] = "m.reaction".into();
        event["room_id"] = ROOM.into();
        event
    };
    move |request| {
        let (_, named) = request.path.rsplit_once('/')?;
        if request.path.contains("/context/") {
            let (event, from) = match named.strip_prefix("$r") {
                Some(at) => {
                    let at: usize = at.parse().ok()?;
                    (reaction(at), at + 1)
                }
                None => (raw(named, ANN, text("x")), 0),
            };
            let start = (named != "$1").then(|| format!("p{from}"));
            return json_of(json!({
                "event": event, "events_before": [], "start": start,
                "events_after": [], "state": [],
            }));
        }
        let from = request
            .query
            .split('&')
            .find_map(|part| part.strip_prefix("from=p"));
        let at: usize = from?.parse().ok()?;
        if at >= broken {
            return Some(fake::Reply::Status(400, "{}".to_owned()));
        }
        if at >= pages {
            let mut first = raw("$1", ANN, text("stop"));
            first["room_id"] = ROOM.into();
            return json_of(json!({ "chunk": [first], "start": "p" }));
        }
        json_of(json!({ "chunk": [reaction(at)], "start": "p", "end": format!("p{}", at + 1) }))
    }
}

/// Much of what a room holds is no message. A page that found none because of that says so,
/// and from where to go on: only where the server has nothing more to tell is the start of
/// the room.
#[tokio::test]
async fn a_page_without_messages_says_whether_the_room_begins_there() {
    let ignored = IgnoredSet::default();
    let server = server(quiet_room(READ_PAGES + 2, usize::MAX)).await;
    let room = room_of(&server).await;
    let one = page(&room, "$200", 5, &ignored).await.unwrap();
    assert!(one.messages.is_empty() && !one.start, "{one:?}");
    let next = one.next.unwrap();
    assert_eq!(next, format!("$r{}", READ_PAGES - 1));
    // From there it goes on, to the first thing in the room and no further.
    let two = page(&room, &next, 5, &ignored).await.unwrap();
    assert_eq!(two.messages.len(), 1);
    assert_eq!(two.messages[0].body, "stop");
    assert!(two.start && two.next.is_none(), "{two:?}");
    let none = page(&room, "$1", 5, &ignored).await.unwrap();
    assert!(none.messages.is_empty() && none.start && none.next.is_none());

    // The server fails on the way: what was looked at was, and that is not the start.
    let server = self::server(quiet_room(usize::MAX, 3)).await;
    let room = room_of(&server).await;
    let one = page(&room, "$200", 5, &ignored).await.unwrap();
    assert!(one.messages.is_empty() && !one.start, "{one:?}");
    assert_eq!(one.next.as_deref(), Some("$r2"));
    // It fails at once: nothing can be said.
    let server = self::server(quiet_room(usize::MAX, 0)).await;
    let room = room_of(&server).await;
    let told = why(page(&room, "$200", 5, &ignored).await);
    assert!(told.contains("could not load older messages"), "{told}");
}

/// How often the server was asked whether the account has a key backup.
fn backup_asked(server: &fake::Server) -> usize {
    let asked = server.requests();
    let backup = asked
        .iter()
        .filter(|r| r.path.ends_with("/room_keys/version"));
    backup.count()
}

/// Before `$200` stands `locked`, and once more on every page before that, without end.
fn locked_pages(
    locked: impl Fn(&str) -> Value + Send + Sync + 'static,
) -> impl Fn(&fake::Request) -> Option<fake::Reply> + Send + Sync + 'static {
    move |request| {
        if request.path.ends_with("/room_keys/version") {
            return Some(fake::Reply::Status(400, "{}".to_owned()));
        }
        if request.path.ends_with("/context/$200") {
            return json_of(json!({
                "event": raw("$200", ANN, text("x")), "events_before": [locked("$l0")],
                "start": "p1", "events_after": [], "state": [],
            }));
        }
        let from = request
            .query
            .split('&')
            .find_map(|part| part.strip_prefix("from=p"));
        let at: usize = from?.parse().ok()?;
        json_of(json!({
            "chunk": [locked(&format!("$l{at}"))], "start": "p", "end": format!("p{}", at + 1),
        }))
    }
}

/// Whether the account has a key backup is part of why a message cannot be read, and only the
/// server knows it. For a page it is asked once, however many of its messages cannot be read
/// and even if it does not say.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_is_asked_about_the_key_backup_once_for_a_page() {
    let ignored = IgnoredSet::default();
    let server = server(locked_pages(|id| encrypted_event(id, ANN))).await;
    let room = room_of(&server).await;
    let all = page(&room, "$200", 1000, &ignored).await.unwrap();
    let said: Vec<&str> = all.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(said, [UtdWhy::HistoryNoBackup.text(); READ_PAGES + 1]);
    assert_eq!(backup_asked(&server), 1);

    // It has no part in why these cannot be read: no room encrypts its messages so.
    let server = self::server(locked_pages(|id| {
        let mut event = encrypted_event(id, ANN);
        event["content"] = json!({
            "algorithm": "m.olm.v1.curve25519-aes-sha2", "sender_key": "k", "ciphertext": {},
        });
        event
    }))
    .await;
    let room = room_of(&server).await;
    let all = page(&room, "$200", 1000, &ignored).await.unwrap();
    let said: Vec<&str> = all.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(said, [UtdWhy::Unsupported.text(); READ_PAGES + 1]);
    assert_eq!(backup_asked(&server), 0);
}

/// Of one message, too, only somebody who is told why it cannot be read has the server asked
/// about the key backup: not one who wants to change it or to react to it.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_is_asked_about_the_key_backup_only_to_say_why() {
    let ignored = IgnoredSet::default();
    let server = server(|request| {
        if request.path.ends_with("/event/$1") {
            return json_of(encrypted_event("$1", fake::ME));
        }
        let nothing = json!({ "chunk": [] });
        let related = request.path.contains("/relations/$1/");
        related.then(|| json_of(nothing)).flatten()
    })
    .await;
    let room = room_of(&server).await;
    let told = why(react(&room, "$1", "ok", &ignored).await);
    assert!(told.contains("cannot be read here"), "{told}");
    let told = why(edit(&room, "$1", "bot", "new", None, &ignored).await);
    assert!(told.contains("cannot be read here"), "{told}");
    assert_eq!(backup_asked(&server), 0);
    let message = find(&room, "$1", &ignored).await.unwrap().message;
    assert_eq!(message.body, UtdWhy::HistoryNoBackup.text());
    assert_eq!(backup_asked(&server), 1);
}

/// No answer about the key backup is waited for when the time for the whole is over.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_does_not_wait_past_its_time_for_why_it_cannot_be_read() {
    let server = server(|request| {
        let backup = request.path.ends_with("/room_keys/version");
        backup.then_some(fake::Reply::Never)
    })
    .await;
    let room = room_of(&server).await;
    let mut in_room = InRoom::new(&room).saying_why(Instant::now());
    let events = vec![locked(&encrypted_event("$1", ANN))];
    let rules = RoomVersionRules::V11;
    let ignored = IgnoredSet::default();
    let me = room.own_user_id();
    let page = messages_in(events, Some(&mut in_room), me, &rules, &ignored, true);
    let page = rt::timeout(Duration::from_secs(5), page).await;
    let page = page.expect("it does not wait");
    assert_eq!(page[0].body, UtdWhy::NoKey.text());
}

// ----- against a real homeserver -----------------------------------------------------------

/// Every tool of an agent against a real homeserver, in an encrypted room, for a person
/// whom the account has verified (by comparing emoji, as people do): the agent answers
/// a message, edits what it said, reacts, reads back (to the beginning of the room, and
/// with a later edit), and downloads the person's file, also the one that an edit put in the
/// place of another. What the person sends from a device that is not verified is not
/// downloaded.
///
/// `cargo test matrix::agent -- --ignored --test-threads=1`; makes its own accounts (see
/// `testing::new_account`).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn an_agent_answers_edits_reacts_reads_back_and_downloads_a_verified_users_files() {
    use std::time::Duration;

    use matrix_sdk::attachment::AttachmentConfig;
    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
    use matrix_sdk::ruma::events::InitialStateEvent;
    use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
    use matrix_sdk::ruma::events::room::message::{
        ReplacementMetadata, RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::agent::keep::Folder;
    use crate::agent::mcp::{Config, Server};
    use crate::agent::serve::{Limits, Served};
    use crate::matrix::testing::{
        accept_invitations, first_device, homeserver, new_account, plain_login, worker_paths,
    };
    use crate::matrix::verify::on_a_server::verify_each_other;
    use crate::matrix::{MatrixCmd, SecretStoreMode};

    fn png(width: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        crate::images::demo_picture(width, 30)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    // The account that `serve` runs as, and the person, who verify each other.
    let (name, password) = new_account("ratagent").await;
    let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
    let (account, mut events) = first_device(&root, &name, &password).await;
    let (person_name, person_password) = new_account("ratagentuser").await;
    let (person, person_sync) = plain_login(&person_name, &person_password).await;
    let person_id = person.user_id().unwrap().to_owned();
    let account_id = UserId::parse(format!("@{name}:{}", person_id.server_name())).unwrap();
    verify_each_other(&account, &mut events, &account_id, &person).await;

    // The agent's room is another one than the direct chat of the verification.
    let mut create = CreateRoom::new();
    create.name = Some("agent tools test".to_owned());
    create.invite = vec![account_id.clone()];
    create.initial_state = vec![
        InitialStateEvent::with_empty_state_key(
            RoomEncryptionEventContent::with_recommended_defaults(),
        )
        .to_raw_any(),
    ];
    let room = person.create_room(create).await.expect("room");
    let room_id = room.room_id().to_string();
    accept_invitations(&account, &mut events, &[room_id.clone()].into()).await;
    account.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    drop(account);

    let paths = worker_paths(&root, "a");
    let served = match Served::start(&paths, SecretStoreMode::Auto, Limits::default()).await {
        Ok(served) => served,
        Err(err) => panic!("serve did not start on the saved session: {err:?}"),
    };
    let folder = root.join("files");
    std::fs::create_dir(&folder).unwrap();
    let server = Arc::new(Server::new(Config {
        socket: paths.agent_socket(),
        profile: "a".into(),
        room: room_id.clone(),
        name: "builder".into(),
        from: vec![person_id.to_string()],
        trust: Trust::Verified,
        media: Some(Arc::new(Folder::open(&folder).unwrap())),
        send: None,
    }));
    let (mut input, server_input) = tokio::io::duplex(64 * 1024);
    let (server_output, output) = tokio::io::duplex(1024 * 1024);
    let mut output = BufReader::new(output).lines();
    let running = tokio::spawn(server.run(server_input, server_output));
    // One tool call after the other: what it hands out, or why it does not.
    let mut call = async |tool: &str, arguments: Value| -> std::result::Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        });
        let line = format!("{request}\n");
        input.write_all(line.as_bytes()).await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(90), output.next_line())
            .await
            .expect("an answer in time")
            .unwrap()
            .expect("the server goes on");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        if result["isError"] == json!(true) {
            Err(text)
        } else {
            Ok(serde_json::from_str(&text).unwrap())
        }
    };
    let of = |payload: &Value, id: &str| -> Option<Value> {
        payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["event_id"] == id)
            .cloned()
    };

    // Another device of the person, which nobody verified. That it is new also makes the
    // account ask for the person's keys, with its own signature on them by now.
    let loose = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await
        .unwrap();
    loose
        .matrix_auth()
        .login_username(&person_name, &person_password)
        .send()
        .await
        .unwrap();
    loose.sync_once(SyncSettings::default()).await.unwrap();

    let question = room
        .send(RoomMessageEventContent::text_plain("which one is it?"))
        .await
        .unwrap()
        .response
        .event_id;
    // Taken as the person's once the keys are there.
    let mut seen = None;
    let counts = async {
        loop {
            let payload = call("read_messages", json!({})).await;
            let message = payload
                .as_ref()
                .ok()
                .and_then(|payload| of(payload, question.as_str()));
            if let Some(message) = &message
                && message["from_user"] == json!(true)
            {
                return;
            }
            seen = Some((payload.err(), message));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let counted = tokio::time::timeout(Duration::from_secs(90), counts).await;
    assert!(
        counted.is_ok(),
        "the person's message does not count as theirs: {seen:?}"
    );

    // The answer, and its edit.
    let sent = call(
        "send_message",
        json!({ "text": "the first", "reply_to": question }),
    )
    .await
    .unwrap();
    let answer = sent["event_id"].as_str().unwrap().to_owned();
    call(
        "edit_message",
        json!({ "event_id": answer, "text": "the **second**" }),
    )
    .await
    .unwrap();
    let edited = async {
        loop {
            let payload = call("read_messages", json!({})).await.unwrap();
            if let Some(message) = of(&payload, &answer)
                && message["edited"] == json!(true)
            {
                return message;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let edited = tokio::time::timeout(Duration::from_secs(30), edited)
        .await
        .expect("the edit shows");
    assert_eq!(edited["body"], "[builder] the **second**");
    assert_eq!(edited["reply_to"], question.as_str());
    let refused = call("edit_message", json!({ "event_id": question, "text": "x" })).await;
    assert!(refused.is_err(), "{refused:?}");

    // A reaction, twice.
    let reaction = json!({ "event_id": question, "key": "\u{1F44D}" });
    let first = call("react", reaction.clone()).await.unwrap();
    assert_eq!(first["already"], json!(false));
    let second = call("react", reaction).await.unwrap();
    assert_eq!(second["already"], json!(true));

    // A file, and the one that an edit puts in its place.
    let (one, two) = (png(40), png(50));
    let send = async |room: &Room, name: &str, bytes: &[u8]| {
        room.send_attachment(
            name,
            &mime::IMAGE_PNG,
            bytes.to_vec(),
            AttachmentConfig::new(),
        )
        .await
        .unwrap()
        .event_id
    };
    let picture = send(&room, "../one.png", &one).await;
    let saved = call("download_media", json!({ "event_id": picture }))
        .await
        .unwrap();
    assert_eq!(saved["mime"], "image/png");
    assert_eq!(
        (&saved["width"], &saved["height"]),
        (&json!(40), &json!(30))
    );
    let path = std::path::PathBuf::from(saved["saved_path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), folder.canonicalize().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), one);

    let other = send(&room, "two.png", &two).await;
    let other = room.event(&other, None).await.unwrap();
    let other: Value = serde_json::from_str(other.raw().json().get()).unwrap();
    let other: RoomMessageEventContentWithoutRelation =
        serde_json::from_value(other["content"].clone()).unwrap();
    let edit = RoomMessageEventContent::new(other.msgtype)
        .make_replacement(ReplacementMetadata::new(picture.clone(), None));
    room.send(edit).await.unwrap();
    let saved = call("download_media", json!({ "event_id": picture }))
        .await
        .unwrap();
    assert_eq!(saved["width"], json!(50));
    let path = std::path::PathBuf::from(saved["saved_path"].as_str().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), two);

    // The same person, from the device that is not verified; and a message without a file.
    let loose_room = loose.get_room(room.room_id()).expect("the room is known");
    let unverified = send(&loose_room, "three.png", &one).await;
    for id in [&unverified, &question] {
        let refused = call("download_media", json!({ "event_id": id })).await;
        assert!(refused.is_err(), "{refused:?}");
    }
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);

    // What stands before the first picture.
    let page = call(
        "read_messages",
        json!({ "before_event_id": picture, "limit": 2 }),
    )
    .await
    .unwrap();
    let page: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["event_id"].as_str().unwrap())
        .collect();
    assert_eq!(page, [question.as_str(), answer.as_str()]);

    // The person edits the question at last. The edit stands at the room's end, and a page
    // from before it has the question as it is now all the same, whether or not the server
    // sends edits along.
    let edit = RoomMessageEventContent::text_plain("which two are they?")
        .make_replacement(ReplacementMetadata::new(question.clone(), None));
    room.send(edit).await.unwrap();
    let page = call(
        "read_messages",
        json!({ "before_event_id": answer, "limit": 1 }),
    )
    .await
    .unwrap();
    let edited = of(&page, question.as_str()).expect("the question");
    assert_eq!(edited["body"], "which two are they?");
    assert_eq!(
        (&edited["edited"], &edited["from_user"]),
        (&json!(true), &json!(true))
    );
    // The room begins with it: what stands before is no message, and nothing is missing.
    let page = call("read_messages", json!({ "before_event_id": question }))
        .await
        .unwrap();
    assert_eq!(page, json!({ "messages": [] }));

    drop(input);
    let _ = tokio::time::timeout(Duration::from_secs(10), running).await;
    served.stop().await;
    person_sync.abort();
    let _ = room.leave().await;
    let _ = loose.matrix_auth().logout().await;
    let _ = person.matrix_auth().logout().await;
    let _ = std::fs::remove_dir_all(root);
}
