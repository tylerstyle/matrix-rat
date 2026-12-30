use super::{EventDedup, dedup_with_latest};
use crate::model::{ItemRef, Message, MsgKind, Reaction};

fn test_event(uid: &str, event: &str, body: &str) -> Message {
    Message {
        id: uid.to_owned(),
        item: Some(ItemRef::Event(event.to_owned())),
        body: body.to_owned(),
        day: "Today".to_owned(),
        ..Message::default()
    }
}

fn test_marker(uid: &str) -> Message {
    Message {
        id: uid.to_owned(),
        kind: MsgKind::ReadMarker,
        ..Message::default()
    }
}

fn summary(messages: &[Message]) -> Vec<(&str, Option<&str>, &str)> {
    messages
        .iter()
        .map(|m| {
            let key = match m.item.as_ref() {
                Some(ItemRef::Event(id)) => Some(id.as_str()),
                Some(ItemRef::Transaction(id)) => Some(id.as_str()),
                None => None,
            };
            (m.id.as_str(), key, m.body.as_str())
        })
        .collect()
}

#[test]
fn dedup_collapses_repeated_block_with_latest_content() {
    use crate::model::{ReadBy, Reader};

    let stale_reader = ReadBy {
        readers: vec![Reader {
            name: "Bob".to_owned(),
            time: "12:00".to_owned(),
            ..Default::default()
        }],
        total: 1,
    };
    let fresh_reader = ReadBy {
        readers: vec![Reader {
            name: "Carol".to_owned(),
            time: "12:05".to_owned(),
            ..Default::default()
        }],
        total: 1,
    };

    let mut e471_first = test_event("u1", "$471", "original 471");
    e471_first.read_by = stale_reader;
    let mut e471_later = test_event("u6", "$471", "edited 471");
    e471_later.edited = true;
    e471_later.reactions = vec![Reaction {
        key: "👍".to_owned(),
        count: 1,
        own: true,
        failed: false,
    }];
    // SDK moved the receipt off the trailing copy; copy 1 held a stale receipt.
    e471_later.read_by = ReadBy::default();

    let e472_first = test_event("u2", "$472", "v1 472");
    let e472_middle = test_event("u7", "$472", "v2 472");
    let mut e472_last = test_event("u11", "$472", "v3 472");
    e472_last.read_by = fresh_reader.clone();

    let e473_first = test_event("u3", "$473", "473");
    let mut e473_later = test_event("u8", "$473", "Message deleted");
    e473_later.kind = MsgKind::Redacted;

    let mut messages = vec![
        test_event("u0", "$470", "470"),
        e471_first,
        e472_first,
        e473_first,
        test_event("u4", "$474", "474 v1"),
        e471_later,
        e472_middle,
        e473_later,
        test_event("u9", "$474", "474 v2"),
        test_event("u10", "$475", "475"),
        e472_last,
    ];

    let mut dedup = EventDedup::default();
    dedup.dedup(&mut messages);

    assert_eq!(
        summary(&messages),
        vec![
            ("u0", Some("$470"), "470"),
            ("u1", Some("$471"), "edited 471"),
            ("u2", Some("$472"), "v3 472"),
            ("u3", Some("$473"), "Message deleted"),
            ("u4", Some("$474"), "474 v2"),
            ("u10", Some("$475"), "475"),
        ]
    );
    assert!(messages[1].edited);
    assert_eq!(messages[1].reactions.len(), 1);
    assert!(messages[1].read_by.is_empty());
    assert_eq!(messages[2].read_by, fresh_reader);
    assert_eq!(messages[3].kind, MsgKind::Redacted);
}

/// Of an event held twice, the SDK decrypts the copy it finds by position when keys
/// come in from a key file, which can be the first: the second, still locked, does
/// not hide it. Decrypted last, the last copy wins as before.
#[test]
fn dedup_keeps_the_decrypted_copy_of_an_event() {
    let locked = |id: &str, event: &str| {
        let mut message = test_event(id, event, "Unable to decrypt");
        message.kind = MsgKind::Undecryptable;
        message
    };
    let mut messages = vec![
        test_event("u1", "$1", "readable now"),
        locked("u2", "$2"),
        locked("u3", "$1"),
        test_event("u4", "$2", "readable too"),
    ];
    EventDedup::default().dedup(&mut messages);
    assert_eq!(
        summary(&messages),
        vec![
            ("u1", Some("$1"), "readable now"),
            ("u2", Some("$2"), "readable too"),
        ]
    );
    assert!(
        messages
            .iter()
            .all(|message| message.kind != MsgKind::Undecryptable)
    );
}

/// The log hears once of a room's timeline that held events twice, however often it is
/// drawn, and nothing of the messages.
#[test]
fn the_log_says_once_that_a_room_held_events_twice() {
    let mut clean = vec![
        test_event("u0", "$private-a", "secret words"),
        test_event("u1", "$private-b", "more"),
    ];
    clean[0].sender = "Secret Name".to_owned();
    let mut twice = clean.clone();
    twice.extend(clean.clone());
    let drawn = |messages: &[Message]| {
        crate::logging::logged("matrix_rat=debug", || {
            let mut dedup = EventDedup::default();
            for _ in 0..3 {
                dedup.dedup(&mut messages.to_vec());
            }
        })
    };
    assert_eq!(drawn(&clean), "");
    let log = drawn(&twice);
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("net=\"room\" copies=2"), "{log}");
    for private in ["private", "secret", "Secret", "$"] {
        assert!(!log.contains(private), "{private} in the log: {log}");
    }
}

#[test]
fn dedup_keeps_non_event_items_and_clean_list_untouched() {
    let local = |uid: &str, txn: &str, body: &str| Message {
        id: uid.to_owned(),
        item: Some(ItemRef::Transaction(txn.to_owned())),
        body: body.to_owned(),
        ..Message::default()
    };
    let virtual_msg = |uid: &str, body: &str| Message {
        id: uid.to_owned(),
        item: None,
        body: body.to_owned(),
        ..Message::default()
    };

    let original = vec![
        test_event("u0", "$1", "one"),
        test_marker("rm"),
        test_event("u1", "$2", "two"),
        virtual_msg("v0", "virtual"),
        local("l0", "txn-a", "sending a"),
        local("l1", "txn-b", "sending b"),
    ];
    let mut messages = original.clone();
    let mut dedup = EventDedup::default();
    dedup.dedup(&mut messages);
    assert_eq!(summary(&messages), summary(&original));

    // Reusing the scratch buffer on another repeat-free update does not reallocate it.
    let cap_before = dedup.seen.capacity();
    assert!(cap_before >= original.len());
    dedup.dedup(&mut messages);
    assert_eq!(dedup.seen.capacity(), cap_before);
    assert_eq!(summary(&messages), summary(&original));

    // Even if the slow path runs (as after a hash collision), a unique list stays intact.
    dedup_with_latest(&mut messages);
    assert_eq!(summary(&messages), summary(&original));

    // Non-event items stay untouched when another event in the list repeats.
    let mut mixed = vec![
        test_event("u0", "$1", "one old"),
        virtual_msg("v0", "virtual 1"),
        test_event("u1", "$1", "one new"),
        virtual_msg("v1", "virtual 2"),
        local("l0", "txn-a", "echo 1"),
        local("l1", "txn-a", "echo 2"),
    ];
    dedup.dedup(&mut mixed);
    assert_eq!(
        summary(&mixed),
        vec![
            ("u0", Some("$1"), "one new"),
            ("v0", None, "virtual 1"),
            ("v1", None, "virtual 2"),
            ("l0", Some("txn-a"), "echo 1"),
            ("l1", Some("txn-a"), "echo 2"),
        ]
    );
}

#[test]
fn dedup_keeps_read_marker_after_its_anchor_event() {
    let mut dedup = EventDedup::default();
    let run = |dedup: &mut EventDedup, mut list: Vec<Message>| -> Vec<String> {
        dedup.dedup(&mut list);
        list.into_iter()
            .map(|m| match m.kind {
                MsgKind::ReadMarker => "RM".to_owned(),
                _ => m.body,
            })
            .collect()
    };

    // ReadMarker before the repeated block stays before it.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_marker("rm"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "RM", "471'", "472'", "473"]
    );

    // ReadMarker placed by the SDK between copy 1 and copy 2 (fully_read = $472 before
    // replay): stays right after $472', before $473 (or trailing when nothing follows).
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_marker("rm"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_marker("rm"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
            ],
        ),
        ["470", "471'", "472'", "RM"]
    );

    // ReadMarker placed inside copy 2 (set_fully_read_event($472) after replay):
    // relocates right after surviving $472', whether or not $475 follows.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$473", "473"),
                test_event("u4", "$474", "474"),
                test_event("u5", "$471", "471'"),
                test_event("u6", "$472", "472'"),
                test_marker("rm"),
                test_event("u7", "$473", "473'"),
                test_event("u8", "$474", "474'"),
                test_event("u9", "$475", "475"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473'", "474'", "475"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$473", "473"),
                test_event("u4", "$474", "474"),
                test_event("u5", "$471", "471'"),
                test_event("u6", "$472", "472'"),
                test_marker("rm"),
                test_event("u7", "$473", "473'"),
                test_event("u8", "$474", "474'"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473'", "474'"]
    );

    // ReadMarker immediately after copy 2, after the block, or at index 0.
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
                test_marker("rm"),
                test_event("u5", "$473", "473"),
            ],
        ),
        ["470", "471'", "472'", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_event("u0", "$470", "470"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$471", "471'"),
                test_event("u3", "$472", "472"),
                test_marker("rm"),
                test_event("u4", "$473", "473"),
            ],
        ),
        ["470", "471'", "472", "RM", "473"]
    );
    assert_eq!(
        run(
            &mut dedup,
            vec![
                test_marker("rm"),
                test_event("u1", "$471", "471"),
                test_event("u2", "$472", "472"),
                test_event("u3", "$471", "471'"),
                test_event("u4", "$472", "472'"),
            ],
        ),
        ["RM", "471'", "472'"]
    );
}
