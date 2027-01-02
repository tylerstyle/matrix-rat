use std::time::Duration;

/// A pinned event looked up again after it changed (it was deleted, say) has one
/// place in the order of what is let go first: the place left behind by the old
/// entry would put the new one out long before its turn.
#[test]
fn a_pinned_event_looked_up_again_has_one_place() {
    use super::{CachedPinned, PINNED_CACHE_MAX, PinnedCache};

    let entry = || CachedPinned {
        sender_id: None,
        sent_at: None,
        snippet: String::new(),
        redacted: false,
        undecryptable: false,
        no_text: false,
    };
    let mut cache = PinnedCache::default();
    cache.insert("!r".into(), "$kept".into(), entry());
    cache.invalidate_room_event("!r", "$kept");
    cache.insert("!r".into(), "$kept".into(), entry());
    assert_eq!(cache.order.len(), cache.entries.len());
    // As many others as there is room for besides it: it stays.
    for n in 1..PINNED_CACHE_MAX {
        cache.insert("!r".into(), format!("${n}"), entry());
    }
    assert!(cache.get("!r", "$kept").is_some());
    assert_eq!(cache.order.len(), PINNED_CACHE_MAX);
    // One more: now it is the oldest, and goes.
    cache.insert("!r".into(), "$last".into(), entry());
    assert!(cache.get("!r", "$kept").is_none());
    assert_eq!(cache.order.len(), cache.entries.len());
}

/// The pinned list shows the edits of a message that count, as the timeline does.
#[tokio::test]
async fn the_pinned_list_shows_only_the_edits_that_count() {
    use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
    use crate::matrix::search::testing::{edit, event, keep, message, text};
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let pinned = json!({ "pinned": ["$sealed", "$changed", "$open"] });
    let room = fake::joined(false, vec![fake::state("m.room.pinned_events", "", pinned)]);
    let server = fake::Server::start(json!({ "join": { "!room:localhost": room } })).await;
    let client = fake::client(&server).await;
    let room = client.get_room(room_id!("!room:localhost")).unwrap();
    let sent = |id: &str, came| event(&message(id, text("as sent")), came);
    let edited =
        |id: &str, of: &str, at, body: &str, came| event(&edit(id, of, at, text(body)), came);
    let kept = [
        sent("$sealed", Encrypted),
        edited("$1", "$sealed", 2_000, "in the clear", InTheClear),
        sent("$changed", Encrypted),
        edited("$2", "$changed", 2_000, "as edited", Encrypted),
        edited("$3", "$changed", 3_000, "in the clear", InTheClear),
        sent("$open", InTheClear),
        edited("$4", "$open", 2_000, "in the clear", InTheClear),
    ];
    keep(&room, &kept).await;

    let (list, note) = crate::matrix::moderation::fetch_pinned(
        &room,
        &Default::default(),
        &Default::default(),
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(note, None);
    let shown: Vec<_> = list
        .iter()
        .map(|pinned| (pinned.event_id.as_str(), pinned.snippet.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("$open", "in the clear"),
            ("$changed", "as edited"),
            ("$sealed", "as sent"),
        ]
    );
}

/// What was loaded from the server is kept for the session, and with it when it was sent: as a
/// moment, so that another time zone is no reason to ask again, nor a wrong time.
#[tokio::test]
async fn a_pinned_message_that_is_kept_is_told_in_the_time_zone_of_now() {
    use crate::matrix::spaces::fake;
    use crate::time::given::GivenZone;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    let pinned = json!({ "pinned": ["$old"] });
    let state = fake::state("m.room.pinned_events", "", pinned);
    let room = fake::joined(false, vec![state]);
    let old = json!({
        "type": "m.room.message", "event_id": "$old", "sender": "@ann:localhost",
        "room_id": "!room:localhost", "origin_server_ts": 1_797_461_400_000_u64,
        "content": { "msgtype": "m.text", "body": "long ago" },
    });
    let server = fake::Server::answering(
        json!({ "join": { "!room:localhost": room } }),
        Box::new(move |request| {
            (request.path.contains("/event/")).then(|| fake::Reply::Json(old.to_string()))
        }),
    )
    .await;
    let client = fake::client(&server).await;
    let room = client.get_room(room_id!("!room:localhost")).unwrap();
    let (cache, ignored) = Default::default();
    let within = Duration::from_secs(20);
    let zone = GivenZone::hours_east(1);
    for (hours, time, day) in [(1, "23:50", 16), (9, "07:50", 17)] {
        zone.goes(hours);
        let (list, _) =
            crate::matrix::moderation::fetch_pinned(&room, &cache, &ignored, within).await;
        assert_eq!(list[0].snippet, "long ago");
        assert_eq!(list[0].time, time);
        assert_eq!(list[0].date, Some(jiff::civil::date(2026, 12, day)));
    }
}

/// The browser gives no request up by itself: one message that the server says nothing of
/// kept the whole list from being shown, and so did the list of them.
#[tokio::test]
async fn pinned_messages_the_server_does_not_answer_for_do_not_hold_up_the_list() {
    use crate::matrix::spaces::fake;
    use matrix_sdk::ruma::room_id;
    use serde_json::json;

    for listed in [true, false] {
        let pinned = json!({ "pinned": ["$silent"] });
        let state = fake::state("m.room.pinned_events", "", pinned);
        let room = fake::joined(false, if listed { vec![state] } else { vec![] });
        let server = fake::Server::answering(
            json!({ "join": { "!room:localhost": room } }),
            Box::new(|request| {
                let asked = ["/event/", "/state/m.room.pinned_events"];
                let silent = asked.iter().any(|asked| request.path.contains(asked));
                silent.then_some(fake::Reply::Never)
            }),
        )
        .await;
        let client = fake::waiting_client(&server).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let (cache, ignored) = Default::default();
        let within = Duration::from_millis(300);
        let loading = crate::matrix::moderation::fetch_pinned(&room, &cache, &ignored, within);
        let (list, note) = tokio::time::timeout(Duration::from_secs(20), loading)
            .await
            .expect("not answered");
        let shown: Vec<_> = list.iter().map(|pinned| &*pinned.snippet).collect();
        if listed {
            assert_eq!((shown, note), (vec![super::UNAVAILABLE], None));
        } else {
            let why = "Could not load pinned messages: the server did not answer in time";
            assert_eq!((shown, note.as_deref()), (vec![], Some(why)));
        }
    }
}
