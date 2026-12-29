use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::user_id;
use serde_json::json;

use super::{aggregate_events, aggregate_events_with, dedup_raw_events, default_edit_valid};
use crate::collect::tests::AT;
use crate::matrix::collect::archive::tests::{msg_json, plain_ev, rules, utd_ev};
use crate::matrix::collect::archive::{Yielder, build_messages};
use crate::model::{DeletedBy, Deletion, MsgKind};
use crate::time::Zone;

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
