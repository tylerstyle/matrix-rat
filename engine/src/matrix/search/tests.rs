mod on_a_server;

use super::SearchHit;
use crate::matrix::{MatrixCmd, MatrixEvent};

#[test]
fn search_hit_debug_redacts_content() {
    let hit = SearchHit {
        room_id: "!room:example.org".into(),
        event_id: "$ev1:example.org".into(),
        thread_root: Some("$root:example.org".into()),
        room_name: "Top Secret Room".into(),
        sender: "Secret Sender".into(),
        date: "Today".into(),
        snippet: "private message body".into(),
    };
    let dbg = format!("{hit:?}");
    assert!(!dbg.contains("Top Secret Room"));
    assert!(!dbg.contains("Secret Sender"));
    assert!(!dbg.contains("private message body"));
    assert!(!dbg.contains("example.org"), "{dbg}");
    assert_eq!(dbg, "SearchHit(thread: true)");

    let cmd = MatrixCmd::SearchMessages {
        generation: 7,
        query: "secret query text".into(),
    };
    let cmd_dbg = format!("{cmd:?}");
    assert!(!cmd_dbg.contains("secret query text"), "{cmd_dbg}");

    let ev = MatrixEvent::SearchResults {
        generation: 7,
        hits: vec![hit],
        done: true,
        note: Some("note detail".into()),
    };
    let ev_dbg = format!("{ev:?}");
    assert!(!ev_dbg.contains("private message body"), "{ev_dbg}");
    assert!(!ev_dbg.contains("note detail"), "{ev_dbg}");
}

/// A panic inside global message search delivers a terminal `SearchResults`
/// (`done: true` with an error note) instead of leaving the popup spinning.
#[tokio::test]
async fn panicking_global_search_emits_done_results_with_error_note() {
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    super::searching(7, tx, async {
        panic!("synthetic global search panic");
    })
    .await;
    assert!(matches!(
        rx.try_recv(),
        Ok(MatrixEvent::SearchResults {
            generation: 7,
            ref hits,
            done: true,
            note: Some(_),
        }) if hits.is_empty()
    ));
}
