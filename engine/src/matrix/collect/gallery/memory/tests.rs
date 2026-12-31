use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::OwnedEventId;

use super::{EDITS_PER_MESSAGE, KEPT_DELETED, KEPT_REDACTED, Learned, WALK_EDITED};
use crate::collect::Cut;
use crate::gallery::Kind;
use crate::matrix::collect::gallery::GalleryEnd;
use crate::matrix::collect::gallery::tests::{
    AT, Pages, Told, bundling, deleted_message, deletion, edit, ids, locked, media, text, walked,
    walked_on,
};

/// The first walk stops between an edit and its message; the one that goes on
/// lists the message as edited, and the edit is not kept beyond that.
#[tokio::test]
async fn a_walk_that_goes_on_knows_the_edits_the_walk_before_saw() {
    let mut first = Pages::new(vec![(
        vec![edit("$e", AT - 1, "$f", "renamed.pdf"), text("$t", AT - 2)],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::Limit),
            from: Some("t1".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
    );
    let second = || {
        Pages::new(vec![(
            vec![media("$f", AT - 3, "m.file", "first.pdf")],
            None,
        )])
    };
    let mut source = second();
    let on = walked_on(&mut source, 1, Some("t1"), Some(told.memory.clone())).await;
    assert_eq!(source.asked, [Some("t1".to_owned())]);
    assert_eq!(
        on.found,
        [vec![(
            "$f".to_owned(),
            Kind::File,
            "renamed.pdf".to_owned()
        )]]
    );
    assert_eq!(
        format!("{:?}", on.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 0 }",
        "the last page's events; the edit of a message passed is of no use any more"
    );
    // What it went on with is as it was: a walk stopped half-way and asked again
    // from the same place learns it all again.
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 1, deleted: 0 }"
    );
    // Without it, the message would be listed as it was first sent.
    let fresh = walked_on(&mut second(), 1, Some("t1"), None).await;
    assert_eq!(
        fresh.found,
        [vec![("$f".to_owned(), Kind::File, "first.pdf".to_owned())]]
    );
}

/// A deletion seen before the pause hides its message after it, for a server
/// that still hands out the message as it was.
#[tokio::test]
async fn a_walk_that_goes_on_knows_what_the_walk_before_saw_deleted() {
    let mut first = Pages::new(vec![(
        vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 2)],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    let mut second = Pages::new(vec![(
        vec![
            media("$p", AT - 3, "m.image", "gone.png"),
            media("$q", AT - 4, "m.image", "kept.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut second, 1, Some("t1"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
    assert_eq!(on.gone, ["$p"]);
}

/// An event that stays locked on the last page is not in the memory: the next
/// walk, whose first page may bring it again, lists it if it can be read by then.
#[tokio::test]
async fn an_event_that_stays_locked_is_looked_at_again() {
    let mut first = Pages::new(vec![(
        vec![text("$t", AT - 1), locked("$p", AT - 2, "s1")],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 0 }"
    );
    let mut second = Pages::new(vec![(
        vec![media("$p", AT - 2, "m.image", "cat.png")],
        None,
    )]);
    let on = walked_on(&mut second, 5_000, Some("t1"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$p"]]);
}

/// Of one message's many edits, the newest are kept; deletions of events never
/// reached are kept up to a bound.
#[tokio::test]
async fn a_walk_keeps_so_much_at_most() {
    let mut chunk: Vec<TimelineEvent> = (0..EDITS_PER_MESSAGE * 3)
        .map(|n| {
            let name = format!("v{n}.pdf");
            edit(&format!("$e{n}"), AT - 1, "$f", &name)
        })
        .collect();
    chunk.extend(
        (0..KEPT_DELETED + 10).map(|n| deletion(&format!("$d{n}"), AT - 2, &format!("$old{n}"))),
    );
    let mut source = Pages::new(vec![
        (chunk, Some("t1")),
        (vec![text("$t", AT - 3)], Some("t2")),
    ]);
    let told = walked(&mut source, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        format!("WalkMemory {{ seen: 1, edited: 1, deleted: {KEPT_DELETED} }}")
    );
    let mut on = Pages::new(vec![(
        vec![media("$f", AT - 4, "m.file", "first.pdf")],
        None,
    )]);
    let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
    assert_eq!(
        on.found,
        [vec![("$f".to_owned(), Kind::File, "v0.pdf".to_owned())]],
        "the newest edit"
    );
}

/// A walk that goes on and cannot load its first page hands on what it was
/// handed: the next one, from the same place, still knows the events of the last
/// page seen, which its first page may bring again.
#[tokio::test]
async fn a_walk_whose_first_page_fails_keeps_what_it_knew() {
    let mut first = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            text("$t", AT - 2),
        ],
        Some("t1"),
    )]);
    let told = walked(&mut first, 1).await;
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    let mut failing = Pages::new(Vec::new());
    let failed = walked_on(&mut failing, 5_000, Some("t1"), Some(told.memory)).await;
    assert_eq!(
        failed.end,
        GalleryEnd {
            cut: Some(Cut::LoadFailed),
            from: Some("t1".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", failed.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    // The page it then gets brings the last one's picture again: it is not
    // listed twice.
    let mut again = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            media("$q", AT - 3, "m.image", "dog.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut again, 5_000, Some("t1"), Some(failed.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
}

/// The edits of a message not decrypted yet are kept for when it is tried again,
/// however many other messages' edits wait meanwhile.
#[tokio::test]
async fn the_edits_of_a_locked_message_outlast_the_bound() {
    let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
    chunk.extend((0..WALK_EDITED + 10).map(|n| {
        let of = format!("$none{n}");
        edit(&format!("$x{n}"), AT - 2, &of, "x.pdf")
    }));
    chunk.push(locked("$f", AT - 3, "s1"));
    let mut source = Pages::new(vec![(chunk, None)]);
    source
        .keys
        .insert("$f".to_owned(), media("$f", AT - 3, "m.file", "first.pdf"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.last().map(Vec::as_slice),
        Some([("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())].as_slice())
    );
}

/// A page with nothing on it leaves the page looked at last as it was: a walk
/// that ends after it (the next page failing) still hands on that page's events,
/// and the next walk, whose first page brings them again, lists them once.
#[tokio::test]
async fn an_empty_page_keeps_the_page_seen_last() {
    let mut first = Pages::new(vec![
        (
            vec![
                media("$p", AT - 1, "m.image", "cat.png"),
                text("$t", AT - 2),
            ],
            Some("t1"),
        ),
        (Vec::new(), Some("t2")),
    ]);
    let told = walked(&mut first, 5_000).await;
    assert_eq!(
        told.end,
        GalleryEnd {
            cut: Some(Cut::LoadFailed),
            from: Some("t2".to_owned())
        }
    );
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );
    let mut again = Pages::new(vec![(
        vec![
            media("$p", AT - 1, "m.image", "cat.png"),
            media("$q", AT - 3, "m.image", "dog.png"),
        ],
        None,
    )]);
    let on = walked_on(&mut again, 5_000, Some("t2"), Some(told.memory)).await;
    assert_eq!(ids(&on), [vec!["$q"]]);
}

/// Of the events reached as the server deleted them, the last [`KEPT_REDACTED`]
/// are kept, each once: an edit among them is still known as deleted, one reached
/// before them is not any more, and its message is listed with it.
#[tokio::test]
async fn the_last_events_reached_deleted_are_kept() {
    let walk = |others: usize| {
        let mut chunk = vec![deleted_message("$e", AT - 2, "$d")];
        chunk.extend(
            (0..others).map(|n| deleted_message(&format!("$r{n}"), AT - 3, &format!("$x{n}"))),
        );
        chunk.push(bundling("$f", AT - 4, "$e"));
        Pages::new(vec![(chunk, None)])
    };
    let names = |told: &Told| -> Vec<String> {
        told.found
            .concat()
            .into_iter()
            .map(|(_, _, name)| name)
            .collect()
    };
    let kept = walked(&mut walk(KEPT_REDACTED - 1), 5_000).await;
    assert_eq!(names(&kept), ["first.pdf"]);
    assert_eq!(
        format!("{:?}", kept.memory),
        format!(
            "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
            KEPT_REDACTED + 1
        )
    );
    let gone = walked(&mut walk(KEPT_REDACTED), 5_000).await;
    assert_eq!(names(&gone), ["renamed.pdf"], "the oldest went");
    assert_eq!(
        format!("{:?}", gone.memory),
        format!(
            "WalkMemory {{ seen: {}, edited: 0, deleted: {KEPT_REDACTED} }}",
            KEPT_REDACTED + 2
        )
    );

    // Once each, the oldest going first.
    let id = |n: usize| OwnedEventId::try_from(format!("$r{n}")).unwrap();
    let mut learned = Learned::default();
    for n in 0..KEPT_REDACTED {
        learned.keep_redacted(id(n));
    }
    learned.keep_redacted(id(0));
    assert_eq!(learned.redacted.len(), KEPT_REDACTED);
    learned.keep_redacted(id(KEPT_REDACTED));
    assert!(!learned.edit_deleted(&id(0)));
    assert!(learned.edit_deleted(&id(1)));
    assert!(learned.edit_deleted(&id(KEPT_REDACTED)));
}

/// However many messages listed or still locked hold edits, the edits of messages
/// not reached yet are kept besides theirs, up to [`WALK_EDITED`] of them.
#[tokio::test]
async fn the_edits_of_a_message_not_reached_yet_outlast_those_of_locked_ones() {
    let mut chunk = vec![edit("$e", AT - 1, "$f", "renamed.pdf")];
    for n in 0..WALK_EDITED {
        let of = format!("$m{n}");
        chunk.push(edit(&format!("$x{n}"), AT - 2, &of, "x.pdf"));
        chunk.push(locked(&of, AT - 3, "s1"));
    }
    let mut source = Pages::new(vec![
        (chunk, Some("t1")),
        (vec![media("$f", AT - 4, "m.file", "first.pdf")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "renamed.pdf".to_owned())]
    );
    assert_eq!(source.tries, 1);
}
