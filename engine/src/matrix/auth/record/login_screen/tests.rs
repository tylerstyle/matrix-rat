use super::{NOTE, keep_note_in, note_code, note_text, take_note_from};
use crate::matrix::auth::kv::{Kv, MemoryKv};
use crate::matrix::auth::record::{PASSPHRASE, RECORD};
use crate::matrix::auth::{LOGGED_OUT_EXPIRED, LOGGED_OUT_UNTOLD};

#[test]
fn only_known_notes_go_over_a_reload() {
    // Ours, beside the record and the passphrase (in `sessionStorage`).
    assert!(NOTE.starts_with("mr.") && NOTE != RECORD && NOTE != PASSPHRASE);
    for note in [LOGGED_OUT_UNTOLD, LOGGED_OUT_EXPIRED] {
        let code = note_code(note).expect("a known note");
        assert!(!code.contains(' '));
        assert_eq!(note_text(code), Some(note));
    }
    assert_eq!(note_code("Something else."), None);
    assert_eq!(note_text("Something else."), None);
    assert_eq!(note_text(""), None);

    // Consuming `mr.note` clears it so a reload / bfcache restore never replays it,
    // and unknown raw text is never stored or returned.
    let session = MemoryKv::default();
    keep_note_in(&session, "raw untrusted text <script>");
    assert_eq!(session.get(NOTE), None);

    keep_note_in(&session, LOGGED_OUT_UNTOLD);
    assert_eq!(session.get(NOTE).as_deref(), Some("logged-out-untold"));
    assert_eq!(take_note_from(&session), Some(LOGGED_OUT_UNTOLD));
    assert_eq!(session.get(NOTE), None);
    assert_eq!(take_note_from(&session), None);

    // Even a planted arbitrary mr.note value is deleted and yields None.
    session.set(NOTE, "user@example.org secret").unwrap();
    assert_eq!(take_note_from(&session), None);
    assert_eq!(session.get(NOTE), None);
}
