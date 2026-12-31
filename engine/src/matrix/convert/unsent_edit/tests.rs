use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::user_id;
use matrix_sdk_base::store::SerializableEventContent;
use serde_json::{Value, json};

use super::*;
use crate::gallery::testing::attachment;
use crate::model::{MediaKind, PollAnswer};

/// `message` with an edit over it that has this `content` and is of this `event_type`.
fn laid_over(mut message: Message, event_type: &str, content: Value) -> Message {
    let raw = Raw::new(&content).unwrap().cast_unchecked();
    let edit = SerializableEventContent::from_raw(raw, event_type.to_owned());
    let edit = edit.deserialize().expect("it is an event");
    lay_over(
        &mut message,
        edit,
        user_id!("@me:localhost"),
        &HashSet::new(),
    );
    message
}

/// An edit into `new`, with what a client that knows no edits shows.
fn into(new: Value) -> Value {
    json!({
        "msgtype": "m.text",
        "body": "* the words for others",
        "m.new_content": new,
        "m.relates_to": { "rel_type": "m.replace", "event_id": "$e:localhost" },
    })
}

fn said(body: &str) -> Message {
    Message {
        body: body.to_owned(),
        own: true,
        ..Message::default()
    }
}

const TEXT: &str = "m.room.message";

/// Nothing stays of what the message was, as its colours or that it was a `/me`.
#[test]
fn a_message_says_what_the_edit_makes_of_it() {
    let before = Message {
        kind: MsgKind::Emote,
        html: Some("<b>waves</b>".to_owned()),
        file: Some(attachment("a.txt", MediaKind::File)),
        ..said("waves")
    };
    let new = json!({
        "msgtype": "m.text",
        "body": "hello bob",
        "m.mentions": { "user_ids": ["@bob:localhost"] },
    });
    let now = laid_over(before, TEXT, into(new));
    assert_eq!((now.kind, now.body.as_str()), (MsgKind::Text, "hello bob"));
    assert!(now.edited && now.html.is_none() && now.file.is_none());
    let mentions = now.mentions.expect("whom it mentions");
    assert!(mentions.user_ids.contains(user_id!("@bob:localhost")));

    let new = json!({
        "msgtype": "m.emote",
        "body": "waves",
        "format": "org.matrix.custom.html",
        "formatted_body": "<b>waves</b>",
    });
    let now = laid_over(said("hello"), TEXT, into(new));
    assert_eq!((now.kind, now.body.as_str()), (MsgKind::Emote, "waves"));
    assert_eq!(now.html.as_deref(), Some("<b>waves</b>"));
}

/// The same as for a message that comes from a server.
#[test]
fn what_an_edit_says_is_made_safe_and_bounded() {
    let new = |html: String| {
        json!({
            "msgtype": "m.text",
            "body": "red\u{1b}[31m",
            "format": "org.matrix.custom.html",
            "formatted_body": html,
        })
    };
    let html = "<b>red</b><script>alert(1)</script>".to_owned();
    let now = laid_over(said("hello"), TEXT, into(new(html)));
    assert!(!now.body.contains('\u{1b}'), "{:?}", now.body);
    let html = now.html.expect("it is formatted");
    assert!(html.contains("<b>red</b>") && !html.contains("<script"));

    let huge = "a".repeat(super::super::says::MAX_MESSAGE_HTML_BYTES + 1);
    let now = laid_over(said("hello"), TEXT, into(new(huge)));
    assert!(now.html.is_none());
}

fn poll(question: &str, answers: &[&str]) -> Value {
    let answers = answers.iter().enumerate();
    let answers: Vec<_> = answers
        .map(|(n, text)| json!({ "id": format!("a{n}"), "org.matrix.msc1767.text": text }))
        .collect();
    json!({
        "org.matrix.msc3381.poll.start": {
            "question": { "org.matrix.msc1767.text": question },
            "kind": "org.matrix.msc3381.poll.undisclosed",
            "max_selections": 2,
            "answers": answers,
        },
        "org.matrix.msc1767.text": question,
    })
}

const POLL: &str = "org.matrix.msc3381.poll.start";

fn asked() -> Message {
    let answer = |n: usize, votes, own| PollAnswer {
        id: format!("a{n}"),
        text: format!("answer {n}"),
        votes,
        own,
    };
    let poll = PollInfo {
        question: "When?".to_owned(),
        disclosed: true,
        max_selections: 1,
        answers: vec![answer(0, 2, true), answer(1, 3, false)],
        total_voters: 5,
        ended: false,
        editable: true,
    };
    Message {
        poll: Some(poll),
        ..said("When?")
    }
}

/// Somebody may have voted since. That counts for the answer in the same place, as it will if the edit is
/// sent.
#[test]
fn a_poll_asks_what_the_edit_makes_of_it() {
    let question = "Where?".repeat(200);
    let now = laid_over(asked(), POLL, into(poll(&question, &["here"])));
    let poll = now.poll.expect("a poll");
    assert_eq!(poll.question.chars().count(), 600, "it is cut");
    assert!(now.body.contains("Where?") && now.edited);
    assert!(!poll.disclosed && poll.editable && !poll.ended);
    assert_eq!((poll.max_selections, poll.total_voters), (2, 2));
    let [here] = &poll.answers[..] else {
        panic!("{} answers", poll.answers.len());
    };
    assert_eq!(
        (here.text.as_str(), here.votes, here.own),
        ("here", 2, true)
    );
}

/// Such an edit is one of nothing: the timeline would not take it, either. And what is deleted stays so.
#[test]
fn a_message_stays_as_it_is_if_the_edit_is_none_of_it() {
    let words = into(json!({ "msgtype": "m.text", "body": "better" }));
    let other_poll = into(poll("Where?", &["here", "there"]));
    let no_edit = json!({ "msgtype": "m.text", "body": "better" });
    let deleted = Message {
        kind: MsgKind::Redacted,
        ..said("Message deleted")
    };
    for (what, message, event_type, content) in [
        ("words for a poll", asked(), TEXT, words.clone()),
        ("a poll for words", said("hello"), POLL, other_poll),
        ("no edit", said("hello"), TEXT, no_edit),
        ("a deleted message", deleted, TEXT, words),
    ] {
        let (kind, body) = (message.kind, message.body.clone());
        let now = laid_over(message, event_type, content);
        assert_eq!((now.kind, now.body), (kind, body), "{what}");
        assert!(!now.edited, "{what}");
    }
}
