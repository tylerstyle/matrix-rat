use matrix_sdk::deserialized_responses::TimelineEvent;

use super::{MAX_EMPTY_PAGES, RawPage, page_backward_from, resolve_fetched_or_cached};
use crate::collect::Cut;
use crate::collect::tests::AT;
use crate::matrix::collect::archive::Yielder;
use crate::matrix::collect::archive::tests::{msg_json, plain_ev, rules};
use crate::matrix::collect::{ARCHIVE_EVENTS, OLDEST};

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
    // `archive_at` is covered in `collect::tests::writing::first_page_failure_empty_cache_through_archive_at_leaves_no_file`).
    let failed2 =
        page_backward_from(&r, 100, None, &mut yielder, |_| {}, |_, _| async { None }).await;
    let err = resolve_fetched_or_cached(failed2, || async { Ok((Vec::new(), None, 0)) })
        .await
        .expect_err("empty cache after first-page failure must error");
    assert!(!err.to_string().is_empty());
}
