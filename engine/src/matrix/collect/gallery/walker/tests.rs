use serde_json::json;

use crate::collect::Cut;
use crate::gallery::Kind;
use crate::matrix::collect::gallery::tests::{
    AT, ERIN, Pages, Told, bundling, deleted_message, deletion, edit, edit_json, event, ids,
    locked, media, text, walked, walked_on,
};

#[tokio::test]
async fn a_message_is_listed_with_its_newest_edit() {
    let mut source = Pages::new(vec![
        (
            vec![
                edit("$e2", AT - 1, "$f", "third.pdf"),
                edit("$e1", AT - 2, "$f", "second.pdf"),
            ],
            Some("t1"),
        ),
        (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "third.pdf".to_owned())]
    );
    // The edits count as an archive counts them: not at all.
    assert_eq!(told.looked, [0, 1]);
}

#[tokio::test]
async fn a_deleted_message_and_a_deleted_edit_drop_out() {
    let mut source = Pages::new(vec![
        (
            vec![
                deletion("$d1", AT - 1, "$p"),
                deletion("$d2", AT - 2, "$e"),
                edit("$e", AT - 3, "$f", "renamed.pdf"),
            ],
            Some("t1"),
        ),
        (
            vec![
                media("$p", AT - 4, "m.image", "gone.png"),
                media("$f", AT - 5, "m.file", "kept.pdf"),
            ],
            None,
        ),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "kept.pdf".to_owned())]
    );
    // A held copy of it drops out too, at once.
    assert_eq!(told.gone.first().map(String::as_str), Some("$p"));
}

/// A deletion that comes after its message (decrypted late, or a server's pages in
/// another order) still drops the entry, at once.
#[tokio::test]
async fn a_deletion_after_its_message_drops_the_entry() {
    let mut source = Pages::new(vec![
        (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$p")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(ids(&told), [vec!["$p"], vec![]]);
    assert_eq!(told.gone, ["$p"]);
}

/// The newest edit wins by its place in the room, also when it is decrypted only
/// at the end of the walk, after an older one.
#[tokio::test]
async fn an_edit_decrypted_late_still_wins_over_an_older_one() {
    let mut source = Pages::new(vec![
        (
            vec![
                locked("$e2", AT - 1, "s1"),
                edit("$e1", AT - 2, "$f", "second.pdf"),
            ],
            Some("t1"),
        ),
        (vec![media("$f", AT - 3, "m.file", "first.pdf")], None),
    ]);
    source
        .keys
        .insert("$e2".to_owned(), edit("$e2", AT - 1, "$f", "third.pdf"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "second.pdf".to_owned())],
        "while paging"
    );
    assert_eq!(
        told.found.last().unwrap(),
        &[("$f".to_owned(), Kind::File, "third.pdf".to_owned())],
        "after the late decryption"
    );
}

/// What could not be decrypted is tried once more at the end, one attempt per key
/// first: the rest of a key's events only if it came.
#[tokio::test]
async fn locked_messages_are_tried_again_once_per_key() {
    let mut source = Pages::new(vec![(
        vec![
            locked("$a3", AT - 1, "here"),
            locked("$b2", AT - 2, "missing"),
            locked("$a2", AT - 3, "here"),
            locked("$b1", AT - 4, "missing"),
            locked("$a1", AT - 5, "here"),
        ],
        None,
    )]);
    for (id, name) in [("$a1", "one.png"), ("$a2", "two.png"), ("$a3", "three.png")] {
        source
            .keys
            .insert(id.to_owned(), media(id, AT, "m.image", name));
    }
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        source.tries,
        3 + 1,
        "the key that came: all; the other: once"
    );
    assert_eq!(ids(&told), [vec![], vec!["$a3", "$a2", "$a1"]]);
}

/// Another sender cannot rename someone's file by editing it.
#[tokio::test]
async fn an_edit_by_someone_else_is_left_out() {
    let mut source = Pages::new(vec![
        (
            vec![event(edit_json(
                "$e",
                AT - 1,
                "$f",
                "forged.pdf",
                "@mallory:example.org",
            ))],
            Some("t1"),
        ),
        (vec![media("$f", AT - 3, "m.file", "real.pdf")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found[1],
        [("$f".to_owned(), Kind::File, "real.pdf".to_owned())]
    );
}

/// A server may still hold an edit that was deleted among its message's
/// relations: the message is listed without it.
#[tokio::test]
async fn a_deleted_edit_the_server_still_bundles_is_left_out() {
    let bundled = |deleted: bool| {
        let mut pages = Vec::new();
        if deleted {
            pages.push((vec![deletion("$d", AT - 1, "$e")], Some("t1")));
        }
        let mut message = json!({
            "type": "m.room.message",
            "event_id": "$f",
            "sender": ERIN,
            "origin_server_ts": AT - 3,
            "content": {
                "msgtype": "m.file",
                "body": "first.pdf",
                "url": "mxc://example.org/first.pdf",
            },
        });
        message["unsigned"] = json!({
            "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
        });
        pages.push((vec![event(message)], None));
        Pages::new(pages)
    };
    let names = |told: &Told| -> Vec<String> {
        told.found
            .concat()
            .into_iter()
            .map(|(_, _, name)| name)
            .collect()
    };
    let kept = walked(&mut bundled(false), 5_000).await;
    assert_eq!(names(&kept), ["renamed.pdf"], "a bundled edit counts");
    let deleted = walked(&mut bundled(true), 5_000).await;
    assert_eq!(names(&deleted), ["first.pdf"]);
}

/// An edit the server deleted comes without content, and with it went what it
/// was the edit of. Its message, further back, may still hold it among its
/// relations: the message is listed without it.
#[tokio::test]
async fn a_deleted_edit_the_server_emptied_and_still_bundles_is_left_out() {
    let mut message = json!({
        "type": "m.room.message",
        "event_id": "$f",
        "sender": ERIN,
        "origin_server_ts": AT - 3,
        "content": {
            "msgtype": "m.file",
            "body": "first.pdf",
            "url": "mxc://example.org/first.pdf",
        },
    });
    message["unsigned"] = json!({
        "m.relations": { "m.replace": edit_json("$e", AT - 2, "$f", "renamed.pdf", ERIN) }
    });
    let mut source = Pages::new(vec![
        (vec![deletion("$d", AT - 1, "$e")], Some("t1")),
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t2")),
        (vec![event(message)], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
}

/// The deletion of an edit that came before it (a server's pages in another
/// order) leaves nothing kept for its message: a text of it found later is no
/// entry, and nothing is said about it.
#[tokio::test]
async fn an_edit_deleted_after_it_came_leaves_nothing_kept() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 2, "$f", "renamed.pdf")], Some("t1")),
        (
            vec![deletion("$d", AT - 1, "$e"), text("$t", AT - 3)],
            Some("t2"),
        ),
    ]);
    let told = walked(&mut source, 1).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 1 }"
    );
    let mut on = Pages::new(vec![(vec![text("$f", AT - 4)], None)]);
    let on = walked_on(&mut on, 5_000, Some("t2"), Some(told.memory)).await;
    assert!(on.found.concat().is_empty());
    assert!(on.gone.is_empty(), "{:?}", on.gone);
}

/// A deletion that comes after its message drops the entry, and is not kept: the
/// message is not reached again. One of a message not decrypted yet still
/// counts when it is.
#[tokio::test]
async fn a_deletion_after_its_message_is_kept_only_for_one_still_locked() {
    let mut source = Pages::new(vec![
        (vec![media("$p", AT - 2, "m.image", "cat.png")], Some("t1")),
        (
            vec![deletion("$d", AT - 1, "$p"), text("$t", AT - 3)],
            Some("t2"),
        ),
    ]);
    let told = walked(&mut source, 2).await;
    assert_eq!(told.end.cut, Some(Cut::Limit));
    assert_eq!(told.gone, ["$p"]);
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 2, edited: 0, deleted: 0 }"
    );

    let mut source = Pages::new(vec![
        (vec![locked("$p", AT - 2, "s1")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$p")], None),
    ]);
    source
        .keys
        .insert("$p".to_owned(), media("$p", AT - 2, "m.image", "cat.png"));
    let told = walked(&mut source, 5_000).await;
    assert_eq!(source.tries, 1);
    assert!(told.found.concat().is_empty(), "{:?}", ids(&told));
}

/// An edit the server deleted, reached before its deletion (a server's pages in
/// another order) or with no deletion reached at all, is known as deleted all the
/// same: its message, further back, is listed without it where the server still
/// bundles it.
#[tokio::test]
async fn a_deleted_edit_reached_before_its_deletion_is_left_out() {
    let mut source = Pages::new(vec![
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
        (vec![deletion("$d", AT - 1, "$e")], Some("t2")),
        (vec![bundling("$f", AT - 3, "$e")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
    let mut source = Pages::new(vec![
        (vec![deleted_message("$e", AT - 2, "$d")], Some("t1")),
        (vec![bundling("$f", AT - 3, "$e")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found.concat(),
        [("$f".to_owned(), Kind::File, "first.pdf".to_owned())]
    );
}
