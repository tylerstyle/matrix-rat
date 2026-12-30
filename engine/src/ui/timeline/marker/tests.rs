use super::{MISMATCH_MARK, marker};
use crate::images::{Graphics, ImageStore};
use crate::model::{Message, Shield, demo_rooms};
use crate::text::width;
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::timeline::lay::build_rows;

#[test]
fn shields_are_marked_after_the_text() {
    let mut message = Message {
        body: "hello".into(),
        ..Message::default()
    };
    assert_eq!(marker(&message, false), []);
    message.shield = Some(Shield::UnverifiedDevice);
    message.edited = true;
    assert_eq!(
        marker(&message, false),
        [(
            "⚠ from an unverified device (edited)".to_owned(),
            Role::Error
        )]
    );
    // Said once for a run of messages from the same sender, not on every line.
    assert_eq!(
        marker(&message, true),
        [("(edited)".to_owned(), Role::Muted)]
    );
    // Not a warning, only a remark; and it shows up in the laid-out rows.
    message.shield = Some(Shield::NotEncrypted);
    message.edited = false;
    assert_eq!(
        marker(&message, false),
        [("not encrypted".to_owned(), Role::Muted)]
    );
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut room = demo_rooms().remove(0);
    room.messages = vec![message];
    let images = ImageStore::new(Graphics::halfblocks());
    let text: String = build_rows(&room, 60, &theme, None, &images)
        .iter()
        .map(|row| row.line.to_string())
        .collect();
    assert!(
        text.contains("hello") && text.contains("not encrypted"),
        "{text}"
    );
}

#[test]
fn mismatch_mark_is_single_cell_without_vs16() {
    assert_eq!(MISMATCH_MARK, "\u{26a0}");
    assert!(!MISMATCH_MARK.contains('\u{fe0f}'));
    assert_eq!(width(MISMATCH_MARK), 1);
}
