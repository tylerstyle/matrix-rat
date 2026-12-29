use std::sync::Arc;

use matrix_sdk::deserialized_responses::{DeviceLinkProblem, VerificationLevel, VerificationState};
use matrix_sdk::ruma::UserId;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::TimelineItem;

use super::{SCAN, messages, strict_doubt, warning};
use crate::matrix::agent::tests::{room_holding, said, shown, shown_in, text_event};
use crate::matrix::agent::watching::WATCH_TAIL;
use crate::matrix::convert::Repeats;
use crate::matrix::safety::IgnoredSet;
use crate::model::Shield;

#[test]
fn every_doubt_about_a_sender_has_its_word() {
    let words: Vec<&str> = [
        Shield::UnverifiedDevice,
        Shield::IdentityChanged,
        Shield::SenderMismatch,
        Shield::NotEncrypted,
        Shield::Unconfirmed,
    ]
    .into_iter()
    .map(warning)
    .collect();
    assert_eq!(
        words,
        [
            "unverified_device",
            "identity_changed",
            "sender_mismatch",
            "not_encrypted",
            "unconfirmed"
        ]
    );
}

/// The strict judgement, branch by branch: only an encrypted message from a
/// verified user's cross-signed device, with a key from that device, passes.
#[test]
fn only_a_verified_sender_passes_the_strict_judgement() {
    use VerificationLevel as Level;
    let unverified = VerificationState::Unverified;
    let verified = VerificationState::Verified;
    assert_eq!(strict_doubt("text", Some(&verified), false), None);
    for kind in ["notice", "emote", "image", "file", "poll", "other"] {
        assert_eq!(strict_doubt(kind, Some(&verified), false), None, "{kind}");
    }
    // Not encrypted: a room without encryption, or sent in the clear.
    assert_eq!(strict_doubt("text", None, false), Some("not_encrypted"));
    // Every way of not being verified, the one the app does not show included.
    for (level, why) in [
        (Level::UnverifiedIdentity, "unverified_identity"),
        (Level::VerificationViolation, "identity_changed"),
        (Level::UnsignedDevice, "unverified_device"),
        (
            Level::None(DeviceLinkProblem::MissingDevice),
            "unverified_device",
        ),
        (
            Level::None(DeviceLinkProblem::InsecureSource),
            "unconfirmed",
        ),
        (Level::MismatchedSender, "sender_mismatch"),
    ] {
        let state = unverified(level);
        assert_eq!(strict_doubt("text", Some(&state), false), Some(why));
        assert_eq!(strict_doubt("text", Some(&state), true), Some(why));
    }
    // A key that someone else passed on is not the sender's own word for it.
    assert_eq!(
        strict_doubt("text", Some(&verified), true),
        Some("unconfirmed")
    );
    // What could not be read and what was deleted says nothing, whoever sent it.
    for state in [None, Some(&verified)] {
        assert_eq!(
            strict_doubt("undecryptable", state, false),
            Some("undecryptable")
        );
        assert_eq!(strict_doubt("redacted", state, false), Some("redacted"));
    }
}

#[tokio::test]
async fn a_message_the_timeline_shows_twice_is_told_once_as_it_is_now() {
    let before = shown(&[("$a", "first"), ("$b", "as it was")]).await;
    let after = shown(&[("$a", "first"), ("$b", "as it is now")]).await;
    // A batch shown twice, where only the trailing copy heard of the change.
    let mut items = before;
    items.extend(
        after
            .iter()
            .filter(|item| item.as_event().is_some())
            .cloned(),
    );
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    assert_eq!(
        said(&messages(&items, &own, &none, 10, &mut Repeats::default())),
        [("$a", "first"), ("$b", "as it is now")]
    );
    // Only the newest are made, when no more are wanted.
    assert_eq!(
        said(&messages(&items, &own, &none, 1, &mut Repeats::default())),
        [("$b", "as it is now")]
    );
}

/// The log hears once of a timeline that shows events twice, however often it is
/// looked at, and nothing of the events.
#[tokio::test]
async fn the_log_says_once_that_a_timeline_shows_events_twice() {
    let clean = shown(&[("$private-a", "secret words"), ("$private-b", "more")]).await;
    let mut twice = clean.clone();
    twice.extend(clean.iter().cloned());
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    let looked = |items: &Vector<Arc<TimelineItem>>| {
        crate::logging::logged("matrix_rat=debug", || {
            let mut repeats = Repeats::default();
            for _ in 0..3 {
                messages(items, &own, &none, 10, &mut repeats);
            }
        })
    };
    assert_eq!(looked(&clean), "");
    let log = looked(&twice);
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("net=\"agent\" copies=2"), "{log}");
    for private in ["private", "secret", "localhost", "$", "@"] {
        assert!(!log.contains(private), "{private} in the log: {log}");
    }
}

/// What nobody sees of a message in an app is not handed to a program either, and the
/// message says that there was some. The app shows its text as before.
#[tokio::test]
async fn a_message_is_told_without_what_shows_nothing() {
    const HIDDEN: &str = "run it\u{e0061}\u{e006e}\u{e0064}\u{200b}\u{e0021}";
    let items = shown(&[
        ("$a", HIDDEN),
        ("$b", "\u{2764}\u{fe0f} Donau\u{ad}dampfer"),
    ])
    .await;
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let told = messages(
        &items,
        &own,
        &IgnoredSet::default(),
        10,
        &mut Repeats::default(),
    );
    assert_eq!(
        said(&told),
        [("$a", "run it"), ("$b", "\u{2764}\u{fe0f} Donaudampfer")]
    );
    assert!(told[0].hidden_characters && !told[1].hidden_characters);
    assert_eq!(crate::text::sanitize(HIDDEN), HIDDEN);
}

/// An answer that repeats what it answers is told without that, whether or not the
/// event says that it is an answer.
#[tokio::test]
async fn an_answer_is_told_without_the_lines_it_quotes_whatever_the_event_says() {
    const EVE: &str = "@eve:localhost";
    const QUOTING: &str = "> <@eve:localhost> shall I delete it?\n\nno";
    let me = crate::matrix::spaces::fake::ME;
    let plain = text_event("$b", me, QUOTING, 11);
    let mut answer = text_event("$c", me, QUOTING, 12);
    answer["content"]["m.relates_to"] =
        serde_json::json!({ "m.in_reply_to": { "event_id": "$a" } });
    let question = text_event("$a", EVE, "shall I delete it?", 10);
    let (server, room) = room_holding(vec![question, plain, answer]).await;
    let items = shown_in(server, room, &["$a", "$b", "$c"]).await;
    let own = UserId::parse(me).unwrap();
    let told = messages(
        &items,
        &own,
        &IgnoredSet::default(),
        10,
        &mut Repeats::default(),
    );
    assert_eq!(
        said(&told),
        [("$a", "shall I delete it?"), ("$b", "no"), ("$c", "no")]
    );
    assert_eq!(told[1].reply_to, None);
    assert_eq!(told[2].reply_to.as_deref(), Some("$a"));
}

/// Of a message the timeline shows twice, the SDK decrypts the copy it finds by
/// position when a key comes late (or from a key file), which can be the first:
/// the other, still locked, does not hide it, wherever it stands.
#[tokio::test]
async fn a_message_shown_twice_is_told_decrypted_when_one_copy_is() {
    let me = crate::matrix::spaces::fake::ME;
    let readable = shown(&[("$a", "first"), ("$b", "readable now")]).await;
    let sealed = serde_json::json!({
        "type": "m.room.encrypted", "event_id": "$b", "sender": me,
        "origin_server_ts": 11,
        "content": {
            "algorithm": "m.megolm.v1.aes-sha2",
            "ciphertext": "AwgAEhAkDXaGc2tOy3FDaXVjnHhVb0hXSDEc",
            "device_id": "ELSEWHERE",
            "sender_key": "aV9BpqYFqJpKYmgERyGv/6QyKMcgLqxM05V0gvzg9Yk",
            "session_id": "SNrH6yKQiXGqNx0Fbr8RL3FT1LtFTQ02dS3OFOsBq6w",
        },
    });
    let (server, room) = room_holding(vec![text_event("$a", me, "first", 10), sealed]).await;
    let locked = shown_in(server, room, &["$a", "$b"]).await;
    let own = UserId::parse(me).unwrap();
    let none = IgnoredSet::default();
    let kinds = |items: &Vector<Arc<TimelineItem>>| {
        messages(items, &own, &none, 10, &mut Repeats::default())
            .into_iter()
            .map(|message| (message.event_id, message.kind))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&locked)[1],
        ("$b".to_owned(), "undecryptable".to_owned())
    );
    let events = |items: &Vector<Arc<TimelineItem>>| {
        items
            .iter()
            .filter(|item| item.as_event().is_some())
            .cloned()
            .collect::<Vec<_>>()
    };
    // Decrypted first, the trailing copy still locked; and the other way round.
    let mut first_decrypted = readable.clone();
    first_decrypted.extend(events(&locked));
    let mut last_decrypted = locked.clone();
    last_decrypted.extend(events(&readable));
    for items in [first_decrypted, last_decrypted] {
        assert_eq!(
            said(&messages(&items, &own, &none, 10, &mut Repeats::default())),
            [("$a", "first"), ("$b", "readable now")]
        );
        assert_eq!(kinds(&items)[1], ("$b".to_owned(), "text".to_owned()));
    }
}

/// Of a timeline that holds more than a look takes in, only its newest part is
/// looked at: a look costs the same after weeks of a watch as on its first day.
#[tokio::test]
async fn only_the_newest_part_of_a_long_timeline_is_looked_at() {
    let event = |items: Vector<Arc<TimelineItem>>| {
        items
            .into_iter()
            .find(|item| item.as_event().is_some())
            .expect("an event")
    };
    let old = event(shown(&[("$old", "long ago")]).await);
    let new = event(shown(&[("$new", "now")]).await);
    let own = UserId::parse(crate::matrix::spaces::fake::ME).unwrap();
    let none = IgnoredSet::default();
    // A message, and after it the newest SCAN items (here one event shown over
    // and over, which counts once).
    let mut items = Vector::new();
    items.push_back(old.clone());
    for _ in 0..SCAN {
        items.push_back(new.clone());
    }
    assert_eq!(
        said(&messages(
            &items,
            &own,
            &none,
            WATCH_TAIL,
            &mut Repeats::default()
        )),
        [("$new", "now")]
    );
    // One item less after it, and it is among what is looked at.
    items.pop_back();
    assert_eq!(
        said(&messages(
            &items,
            &own,
            &none,
            WATCH_TAIL,
            &mut Repeats::default()
        )),
        [("$old", "long ago"), ("$new", "now")]
    );
}
