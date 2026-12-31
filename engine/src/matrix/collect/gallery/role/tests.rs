use serde_json::json;

use crate::gallery::Kind;
use crate::matrix::collect::gallery::tests::{
    AT, ERIN, Pages, deleted_encrypted, deleted_message, edit, edit_json, event, ids, media, text,
    voice, walked,
};

/// A message the server deleted already comes without content: an entry the app
/// holds of it goes, and so do the edits waiting for it. It is kept as one the
/// server deleted: nothing tells it from an edit.
#[tokio::test]
async fn a_message_the_server_deleted_drops_out() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
        (vec![deleted_message("$p", AT - 3, "$d")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(told.gone, ["$p"]);
    assert!(told.found.concat().is_empty());
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
    );
}

/// A voice message is talk, not something shared; other sound files are files.
#[tokio::test]
async fn voice_messages_are_left_out() {
    let mut source = Pages::new(vec![(
        vec![
            voice("$v", AT - 1),
            media("$s", AT - 2, "m.audio", "song.ogg"),
        ],
        None,
    )]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(ids(&told), [vec!["$s"]]);
}

/// A text that the edit a server holds among its relations made a file is
/// listed as that file.
#[tokio::test]
async fn a_text_a_bundled_edit_made_a_file_is_listed() {
    let mut message = json!({
        "type": "m.room.message",
        "event_id": "$t",
        "sender": ERIN,
        "origin_server_ts": AT - 3,
        "content": { "msgtype": "m.text", "body": "the report follows" },
    });
    message["unsigned"] = json!({
        "m.relations": { "m.replace": edit_json("$e", AT - 2, "$t", "report.pdf", ERIN) }
    });
    let mut source = Pages::new(vec![(vec![event(message), text("$u", AT - 4)], None)]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(
        told.found,
        [vec![("$t".to_owned(), Kind::File, "report.pdf".to_owned())]]
    );
}

/// In an encrypted room, a message the server deleted already is an encrypted
/// event with nothing in it: an entry the app holds of it goes all the same, and
/// so do the edits waiting for it. It is kept as one the server deleted.
#[tokio::test]
async fn an_encrypted_message_the_server_deleted_drops_out() {
    let mut source = Pages::new(vec![
        (vec![edit("$e", AT - 1, "$p", "renamed.png")], Some("t1")),
        (vec![deleted_encrypted("$p", AT - 3, "$d")], None),
    ]);
    let told = walked(&mut source, 5_000).await;
    assert_eq!(told.gone, ["$p"]);
    assert!(told.found.concat().is_empty());
    assert_eq!(
        format!("{:?}", told.memory),
        "WalkMemory { seen: 1, edited: 0, deleted: 1 }"
    );
}
