//! What failed and is tried again by itself is known as such, and what was refused for good is not: only the
//! first still waits.

use super::*;
use crate::model::TriedAgain;

#[tokio::test(flavor = "multi_thread")]
async fn only_what_is_tried_again_by_itself_still_waits_after_it_has_failed() {
    let changes = |edit, deletion, reaction| TriedAgain {
        message: false,
        changes: ChangesWaiting {
            edit,
            deletion,
            reaction,
            vote: false,
        },
    };
    let message = TriedAgain {
        message: true,
        ..TriedAgain::default()
    };
    for (refused, again) in [
        (Refused::Message("hello"), message),
        (Refused::Edit, changes(true, false, false)),
        (Refused::Deletion, changes(false, true, false)),
        (Refused::Reaction, changes(false, false, true)),
    ] {
        for (status, is_known) in [(CUT, again), (403, TriedAgain::default())] {
            let mut stage = Stage::new(refused, status).await;
            match refused {
                Refused::Edit => stage.edit_mine("changed").await,
                Refused::Deletion => stage.delete(ItemRef::Event(MINE.to_owned())).await,
                Refused::Reaction => stage.react_to_bobs().await,
                _ => stage.send("hello").await,
            }
            // (The store can say that a change was refused a moment before the timeline does. For so long it is
            // on its way there still.)
            let is_told = |message: &Message| {
                message.failed_any() && message.waits == ChangesWaiting::default()
            };
            let has_failed = |messages: &[Message]| messages.iter().any(is_told);
            let messages = stage.until(has_failed).await;
            let failed = messages
                .iter()
                .find(|message| message.failed_any())
                .unwrap();
            assert_eq!(failed.tried_again, is_known, "{status}");
            assert_eq!(failed.failed_for_good(), status == 403);
            let waits = usize::from(failed.is_waiting()) + failed.changes_waiting();
            assert_eq!(waits, usize::from(status == CUT));
            assert!(
                messages
                    .iter()
                    .all(|it| std::ptr::eq(it, failed) || !it.is_waiting())
            );
        }
    }
}
