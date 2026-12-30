use matrix_sdk::deserialized_responses::{
    TimelineEvent, UnableToDecryptInfo, UnableToDecryptReason, UnsignedDecryptionResult,
};

use super::extract_event_text;
use crate::matrix::left::testing::BOB;
use crate::matrix::search::testing::Came::{Encrypted, InTheClear};
use crate::matrix::search::testing::{edit, encryption, event, message, text, with_edit_along};

/// What `message` says with `edits` in the cache.
fn says(message: &TimelineEvent, edits: &[TimelineEvent]) -> String {
    extract_event_text(message, edits).unwrap()
}

#[test]
fn an_encrypted_message_is_changed_by_an_encrypted_edit_only() {
    let sent = message("$1", text("as sent"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    for (came, edit_came, wanted) in [
        (Encrypted, Encrypted, "as edited"),
        (Encrypted, InTheClear, "as sent"),
        (InTheClear, InTheClear, "as edited"),
        // The room was made an encrypted one in between.
        (InTheClear, Encrypted, "as edited"),
    ] {
        let kept = [event(&edited, edit_came)];
        assert_eq!(
            says(&event(&sent, came), &kept),
            wanted,
            "{came:?}, the edit {edit_came:?}"
        );
    }
}

/// The same for an edit that the server sends along with the message.
#[test]
fn an_edit_sent_along_with_an_encrypted_message_counts_if_it_was_decrypted_with_it() {
    let sent = message("$1", text("as sent"));
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let along = |came, edit_came| {
        says(
            &with_edit_along(sent.clone(), came, &edited, edit_came),
            &[],
        )
    };
    let decrypted = UnsignedDecryptionResult::Decrypted(encryption().into());
    assert_eq!(along(Encrypted, Some(decrypted)), "as edited");
    assert_eq!(along(Encrypted, None), "as sent");
    assert_eq!(along(InTheClear, None), "as edited");
    // How it came cannot be told.
    let locked = UnsignedDecryptionResult::UnableToDecrypt(UnableToDecryptInfo {
        session_id: None,
        reason: UnableToDecryptReason::Unknown,
    });
    assert_eq!(along(Encrypted, Some(locked)), "as sent");
    // One of another message, or by somebody else.
    for (key, value) in [("sender", BOB), ("event_id", "$other")] {
        let mut edited = edited.clone();
        if key == "sender" {
            edited[key] = value.into();
        } else {
            edited["content"]["m.relates_to"][key] = value.into();
        }
        let message = with_edit_along(sent.clone(), InTheClear, &edited, None);
        assert_eq!(says(&message, &[]), "as sent", "{key}");
    }
}

#[test]
fn an_edit_by_somebody_else_or_of_something_else_or_of_an_edit_changes_nothing() {
    let sent = event(&message("$1", text("as sent")), InTheClear);
    let edited = edit("$2", "$1", 2_000, text("as edited"));
    let mut by_bob = edited.clone();
    by_bob["sender"] = BOB.into();
    let of_another = edit("$2", "$other", 2_000, text("as edited"));
    for other in [by_bob, of_another] {
        assert_eq!(says(&sent, &[event(&other, InTheClear)]), "as sent");
    }
    let edited_again = edit("$3", "$2", 3_000, text("once more"));
    assert_eq!(
        says(
            &event(&edited, InTheClear),
            &[event(&edited_again, InTheClear)]
        ),
        "* as edited"
    );
}

#[test]
fn the_newest_edit_that_counts_is_shown_whatever_came_after_it() {
    let sent = message("$1", text("as sent"));
    let first = edit("$2", "$1", 2_000, text("first"));
    let second = edit("$3", "$1", 3_000, text("second"));
    let third = edit("$4", "$1", 4_000, text("third"));
    let message = event(&sent, Encrypted);
    let (first, second) = (event(&first, Encrypted), event(&second, Encrypted));
    let in_the_clear = event(&third, InTheClear);
    for edits in [
        [first.clone(), second.clone(), in_the_clear.clone()],
        [in_the_clear.clone(), second.clone(), first.clone()],
    ] {
        assert_eq!(says(&message, &edits), "second");
    }
    // From the same moment: the later in the list, which has them as the timeline does.
    let as_well = event(&edit("$5", "$1", 3_000, text("as well")), Encrypted);
    let edits = [second.clone(), as_well.clone(), in_the_clear.clone()];
    assert_eq!(says(&message, &edits), "as well");
    assert_eq!(says(&message, &[as_well, second]), "second");
    // None that is kept counts: the one sent along does.
    let decrypted = UnsignedDecryptionResult::Decrypted(encryption().into());
    let along = edit("$2", "$1", 2_000, text("first"));
    let message = with_edit_along(sent, Encrypted, &along, Some(decrypted));
    assert_eq!(says(&message, &[in_the_clear]), "first");
}
