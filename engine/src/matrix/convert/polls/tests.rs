use std::collections::{HashMap, HashSet};

use super::{Poll, convert_poll};
use crate::model::Message;

#[test]
fn a_poll_made_to_be_huge_is_cut_down() {
    let own = matrix_sdk::ruma::user_id!("@me:example.org").to_owned();
    let mut answers: Vec<(String, String)> = (0..500)
        .map(|n| (format!("a{n}"), format!("Answer {n}")))
        .collect();
    answers.insert(0, (String::new(), "no id".into()));
    answers.insert(1, ("x".repeat(300), "a huge id".into()));
    answers.insert(2, ("long".into(), "y".repeat(5000)));
    let mut message = Message::default();
    let poll = Poll {
        question: "q".repeat(5000),
        disclosed: true,
        max_selections: 1,
        answers,
        votes: HashMap::new(),
        ended: false,
        edited: false,
        editable: false,
    };
    convert_poll(&mut message, poll, &own, &HashSet::new());
    let poll = message.poll.as_ref().unwrap();
    assert_eq!(poll.answers.len(), crate::modal::MAX_POLL_ANSWERS);
    assert_eq!(poll.answers[0].id, "long");
    assert_eq!(poll.answers[0].text.chars().count(), 600);
    assert_eq!(poll.question.chars().count(), 600);
}

#[test]
fn poll_conversion_respects_disclosed_ignored_voters_and_editions() {
    use matrix_sdk::ruma::owned_user_id;
    use std::collections::HashMap;

    let own = owned_user_id!("@alice:example.org");
    let bob = owned_user_id!("@bob:example.org");
    let eve = owned_user_id!("@eve:example.org");
    let ignored = HashSet::from([eve.clone()]);

    let mut votes = HashMap::new();
    votes.insert("a1".to_owned(), vec![own.clone(), eve.clone()]);
    votes.insert("a2".to_owned(), vec![bob.clone(), eve.clone()]);

    let mut msg = Message {
        own: true,
        ..Message::default()
    };
    let poll = Poll {
        question: "Best\u{1b}[31m snack?\nPick one".into(),
        disclosed: false,
        max_selections: 2,
        answers: vec![
            ("a1".into(), "Chips\x07".into()),
            ("a2".into(), "Fruit".into()),
        ],
        votes: votes.clone(),
        ended: false,
        edited: true,
        editable: false,
    };
    convert_poll(&mut msg, poll, &own, &ignored);
    let p = msg.poll.as_ref().expect("poll populated");
    assert!(msg.edited);
    assert_eq!(p.question, "Best[31m snack? Pick one");
    assert!(!p.disclosed);
    assert!(!p.shows_counts());
    assert!(p.is_multi());
    assert!(!msg.editable());
    assert_eq!(p.answers[0].text, "Chips");
    assert_eq!(p.answers[0].votes, 1);
    assert!(p.answers[0].own);
    assert_eq!(p.answers[1].votes, 1);
    assert!(!p.answers[1].own);
    assert_eq!(p.total_voters, 2);
    // Plain fallback must never reveal vote counts for an open undisclosed poll.
    assert!(!msg.body.contains("1 vote"));
    assert!(msg.body.contains("Best[31m snack? Pick one"));

    let mut ended_msg = Message {
        own: true,
        ..Message::default()
    };
    let poll = Poll {
        question: "Winner?".into(),
        disclosed: false,
        max_selections: 1,
        answers: vec![("a1".into(), "One".into()), ("a2".into(), "Two".into())],
        votes,
        ended: true,
        edited: false,
        editable: true,
    };
    convert_poll(&mut ended_msg, poll, &own, &ignored);
    let ended_p = ended_msg.poll.as_ref().unwrap();
    assert!(ended_p.ended);
    assert!(ended_p.shows_counts());
    assert!(!ended_msg.editable());
    assert_eq!(ended_p.winner_max(), 1);
}
