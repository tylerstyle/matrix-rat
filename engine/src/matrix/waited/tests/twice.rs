//! What is in the send queue and in a draft as well.

use super::*;
use crate::matrix::drafts::testing::refuse;
use crate::matrix::waited::twice::take_out;

async fn takes_out(old: &Queue) {
    take_out(&old.store, &|| false).await.unwrap();
}

async fn left(old: &Queue, room: &str, thread: Option<&str>) -> String {
    read_in(&old.store, &place(room, thread)).await.unwrap()
}

async fn keeps(old: &Queue, room: &str, thread: Option<&str>, text: &str) {
    old.draft(&place(room, thread), text, true).await;
}

/// The queue has the message, and the app was killed before it could take it out of the draft.
#[tokio::test]
async fn a_text_that_waits_in_the_queue_is_taken_out_of_the_draft_of_its_place() {
    let folder = Folder::new("twice");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "hello").await;
    let mut in_thread = written("in the thread");
    in_thread["m.relates_to"] = json!({ "rel_type": "m.thread", "event_id": ROOT });
    old.event(ROOM, MESSAGE, in_thread).await;
    old.text(ROOM, "are you there?").await;
    keeps(&old, ROOM, None, "  are you there?\n").await;
    keeps(&old, ROOM, Some(ROOT), "in the thread").await;
    // The same words, but nothing waits there.
    keeps(&old, OTHER, None, "hello").await;
    takes_out(&old).await;
    assert_eq!(left(&old, ROOM, None).await, "");
    assert_eq!(left(&old, ROOM, Some(ROOT)).await, "");
    assert_eq!(left(&old, OTHER, None).await, "hello");
}

/// Several were sent at once, and the user has gone on writing below them.
#[tokio::test]
async fn what_was_written_below_a_text_that_waits_stays_a_draft() {
    let folder = Folder::new("twice-below");
    let mut old = folder.old(1, ME).await;
    for text in ["sent long ago", "one", "two"] {
        old.text(ROOM, text).await;
    }
    keeps(&old, ROOM, None, "one\n\ntwo\n\nthree\n\nfour").await;
    takes_out(&old).await;
    assert_eq!(left(&old, ROOM, None).await, "three\n\nfour");
    // Again: nothing of it waits now.
    takes_out(&old).await;
    assert_eq!(left(&old, ROOM, None).await, "three\n\nfour");
}

#[tokio::test]
async fn a_draft_that_only_begins_like_a_text_that_waits_stays_as_it_is() {
    let folder = Folder::new("twice-alike");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "hello").await;
    old.text(OTHER, "hello").await;
    keeps(&old, ROOM, None, "hello again").await;
    keeps(&old, OTHER, None, "oh,\n\nhello").await;
    takes_out(&old).await;
    assert_eq!(left(&old, ROOM, None).await, "hello again");
    assert_eq!(left(&old, OTHER, None).await, "oh,\n\nhello");
}

#[tokio::test]
async fn a_draft_that_cannot_be_written_does_not_keep_the_others_twice() {
    let folder = Folder::new("twice-refused");
    let mut old = folder.old(1, ME).await;
    for room in [ROOM, OTHER] {
        old.text(room, "hello").await;
        keeps(&old, room, None, "hello").await;
    }
    for (refused, written) in [(ROOM, OTHER), (OTHER, ROOM)] {
        keeps(&old, written, None, "hello").await;
        refuse(&old.store, &[("write", refused)]).await;
        assert!(take_out(&old.store, &|| false).await.is_err());
        refuse(&old.store, &[]).await;
        assert_eq!(left(&old, refused, None).await, "hello");
        assert_eq!(left(&old, written, None).await, "");
        keeps(&old, written, None, "hello").await;
    }
}

/// Another tab has the store now.
#[tokio::test]
async fn a_worker_that_may_not_write_leaves_the_drafts_alone() {
    let folder = Folder::new("twice-fenced");
    let mut old = folder.old(1, ME).await;
    old.text(ROOM, "hello").await;
    keeps(&old, ROOM, None, "hello").await;
    take_out(&old.store, &|| true).await.unwrap();
    assert_eq!(left(&old, ROOM, None).await, "hello");
}

/// Before the user logs in again nothing is written, but asked whether they may be logged out: it
/// is one message, and not a draft too.
#[tokio::test(flavor = "multi_thread")]
async fn a_logout_does_not_count_a_text_twice() {
    let folder = Folder::new("twice-asked");
    let paths = Paths {
        data_dir: folder.session_file(1).with_file_name(""),
        ..folder.paths.clone()
    };
    let mut old = folder.old(1, ME).await;
    old.is_in(&[ROOM, OTHER]).await;
    old.text(ROOM, "hello").await;
    old.text(OTHER, "hello").await;
    keeps(&old, ROOM, None, "hello").await;
    keeps(&old, OTHER, None, "hello\n\nand more").await;
    let asked = Queued::of_ended(&paths, PASSPHRASE, false).await;
    assert_eq!(asked, (Queued::Something(2), vec![place(OTHER, None)]));
    assert_eq!(left(&old, ROOM, None).await, "hello");
}
