use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::tests::{alt, click, drawn, find, key, key_mod, redraw, test_probes, type_text};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::MatrixEvent;
use crate::modal::Modal;
use crate::model::demo_rooms;
use crate::theme::ColorScheme;

#[test]
fn recent_emoji_loads_at_login_drops_other_account_and_steps_categories_in_both_flows() {
    use crate::emoji::{EmojiCategory, RecentEmoji, RecentEntry};
    use crate::storage::MemStorage;

    let storage = MemStorage::default();
    let mut alice_saved = RecentEmoji::for_owner("@alice:example.org");
    alice_saved.record_unicode("🐙");
    alice_saved.save(&storage);

    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    app.bookmarks.stored = true;
    // Before login, nothing is loaded into memory.
    assert!(app.recent_emoji.entries().is_empty());

    // Login as Alice loads Alice's stored recent emoji.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert_eq!(
        app.recent_emoji.entries(),
        &[RecentEntry::Unicode {
            emoji: "🐙".to_owned(),
        }]
    );

    // Session ends without logging out, then Bob logs into the same profile:
    // Alice's recent emoji are dropped, never shown to Bob.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.recent_emoji.entries().is_empty());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:example.org".into(),
    });
    assert!(app.recent_emoji.entries().is_empty());

    // Category chords (Alt-←/→ and Shift-←/→) work in both composer and reaction flows.
    let alt_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
    let alt_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
    let shift_left = InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    let shift_right = InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));

    // Composer flow (no custom packs, no recent yet -> starts at SmileysAndEmotion, wraps Flags <-> Smileys).
    app.rooms = demo_rooms();
    app.perform(Action::OpenEmoji);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.react_to.is_none() && p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_right.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
    ));
    app.on_event(shift_right.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::AnimalsAndNature
    ));
    app.on_event(shift_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::PeopleAndBody
    ));
    app.on_event(alt_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_left.clone());
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
    ));
    // Picking from composer saves Bob's own recent list (overwriting Alice's file).
    app.on_event(key(KeyCode::Enter));
    let bob_reloaded = RecentEmoji::load(&storage, "@bob:example.org");
    assert_eq!(bob_reloaded.entries().len(), 1);
    assert!(
        RecentEmoji::load(&storage, "@alice:example.org")
            .entries()
            .is_empty()
    );

    // Reaction flow: `r` opens QuickReact; `+` morphs into full picker (with Recent first).
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.perform(Action::React);
    assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
    app.on_event(key(KeyCode::Char('+')));
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.react_to.is_some() && p.category == EmojiCategory::Recent
    ));
    app.on_event(shift_right);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::SmileysAndEmotion
    ));
    app.on_event(alt_left);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
    ));
    app.on_event(shift_left);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Flags
    ));
    app.on_event(alt_right);
    assert!(matches!(
        &app.modal,
        Some(Modal::Emoji(p)) if p.category == EmojiCategory::Recent
    ));
}

#[test]
fn emoji_picker_inserts_at_the_cursor() {
    let (mut app, mut terminal) = drawn();
    type_text(&mut app, "ab");
    app.on_event(key(KeyCode::Left));
    app.on_event(alt('e'));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    // Typing searches; Enter takes the first match and closes.
    type_text(&mut app, "thumbsup");
    assert_eq!(app.composer.text(), "ab");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "a👍b");
    assert_eq!(app.focus, Pane::Composer);

    // Arrow keys move through the grid: RECENT has 👍, so Down enters SMILEYS & EMOTION
    // (skipping section headers) before Right/Down/Left picks row 1 col 0 of Smileys.
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    let columns = match &app.modal {
        Some(Modal::Emoji(picker)) => {
            assert_eq!(picker.recent_len(), 1);
            picker.columns
        }
        _ => unreachable!(),
    };
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Right));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    let expected = emojis::Group::SmileysAndEmotion
        .emojis()
        .nth(columns)
        .unwrap()
        .as_str();
    assert_eq!(app.composer.text(), format!("a👍{expected}b"));

    // Esc closes without inserting.
    app.on_event(alt('e'));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), format!("a👍{expected}b"));
}

/// In the terminal Shift keeps the window open, which stands above the message box.
#[test]
fn with_shift_the_emoji_window_stays_and_marks_what_was_picked() {
    let (mut app, mut terminal) = drawn();
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "😃");
    let InputEvent::Mouse(mut press) = click(col, row) else {
        unreachable!()
    };
    press.modifiers = KeyModifiers::SHIFT;
    app.on_event(InputEvent::Mouse(press));
    redraw(&mut app, &mut terminal);
    let Some(Modal::Emoji(picker)) = &app.modal else {
        panic!("the window is closed");
    };
    assert!(matches!(
        picker.selected(),
        Some(crate::modal::Pick::Unicode(emoji)) if emoji.as_str() == "😃"
    ));
    assert_eq!(find(&terminal, "😃"), (col, row), "the grid stays");
    assert_eq!(app.composer.text(), "😃");
    // The box below shows it already.
    let area = app.composer_view.area;
    assert_eq!(terminal.backend().buffer()[(area.x, area.y)].symbol(), "😃");
    // Enter goes on from there.
    app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(app.modal.is_some());
    assert_eq!(app.composer.text(), "😃😃");
}

#[test]
fn emoji_picker_by_mouse() {
    let (mut app, mut terminal) = drawn();
    let (col, row) = find(&terminal, "🙂");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "😃");
    app.on_event(click(col, row));
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "😃");

    // Clicking outside closes it; clicks do not reach what is underneath.
    app.on_event(alt('e'));
    redraw(&mut app, &mut terminal);
    app.on_event(click(5, 5));
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.active, 0);
}
