use crate::action::Action;
use crate::app::tests::{
    alt, arm_recovery, click, connected, drain, find, key, key_mod, redraw, type_text,
};
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::MatrixEvent;
use crate::modal::Modal;

#[test]
fn recovery_settings_download_dir_and_emoji_inputs_edit_and_click_to_place() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    // 1. RecoveryForm: mid-text edits, click-to-place, and secret kept after take_string().
    app.on_matrix(MatrixEvent::Recovery(
        crate::matrix::RecoveryStatus::NeedsKey,
    ));
    arm_recovery(&mut app);
    type_text(&mut app, "EsTj abcd");
    app.on_event(ctrl_key(KeyCode::Left));
    type_text(&mut app, "MID ");
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "EsTj MID abcd");
    app.on_event(click(col + 6, row)); // right on 'I' in "MID"
    app.on_event(key(KeyCode::Delete)); // removes 'I' -> "MD"
    app.on_event(ctrl('e'));
    app.on_event(ctrl('w')); // removes "abcd"
    match &app.modal {
        Some(Modal::Recovery(form)) => assert_eq!(form.key.as_str(), "EsTj MD "),
        other => panic!("unexpected modal: {other:?}"),
    }
    app.on_event(key(KeyCode::Enter));
    let _ = drain(&mut commands);
    match &mut app.modal {
        Some(Modal::Recovery(form)) => {
            assert_eq!(form.key, "");
            form.busy = false;
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    type_text(&mut app, "retrykey");
    match &app.modal {
        Some(Modal::Recovery(form)) => {
            assert_eq!(form.key, "retrykey");
            assert!(!format!("{form:?}").contains("retrykey"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    app.on_event(key(KeyCode::Esc));

    // 2. SettingsMenu::DownloadDir: mid-text editing & click-to-place.
    app.perform(Action::OpenSettings);
    let row_idx = match &app.modal {
        Some(Modal::Settings(m)) => crate::modal::Setting::ALL
            .iter()
            .filter(|s| m.shows(**s))
            .position(|s| *s == crate::modal::Setting::DownloadDir)
            .unwrap(),
        other => panic!("unexpected modal: {other:?}"),
    };
    for _ in 0..row_idx {
        app.on_event(key(KeyCode::Down));
    }
    app.on_event(key(KeyCode::Enter));
    app.on_event(ctrl('u'));
    type_text(&mut app, "/tmp/inbox old");
    app.on_event(ctrl('w')); // -> "/tmp/inbox "
    app.on_event(alt('b'));
    app.on_event(key(KeyCode::Char('2'))); // "/tmp/2inbox "
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "/tmp/2inbox");
    app.on_event(click(col + 6, row)); // right after '2'
    app.on_event(ctrl('k')); // -> "/tmp/2"
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/2");
    app.on_event(key(KeyCode::Esc));

    // 3. EmojiPicker: plain Left/Right step grid; word motion & shortcuts edit query; click places.
    app.on_event(alt('e'));
    type_text(&mut app, "thumbsup extra");
    app.on_event(ctrl('k')); // no-op at end
    app.on_event(ctrl_key(KeyCode::Left)); // before "extra"
    app.on_event(ctrl('k')); // deletes "extra" -> "thumbsup "
    app.on_event(key(KeyCode::Backspace)); // "thumbsup"
    let before_sel = match &app.modal {
        Some(Modal::Emoji(p)) => {
            assert_eq!(p.query, "thumbsup");
            p.selected
        }
        other => panic!("unexpected modal: {other:?}"),
    };
    // Wait: "thumbsup" might only have 1-2 results, use empty or broader query to verify Right steps grid.
    app.on_event(ctrl('u'));
    type_text(&mut app, "smile cat");
    redraw(&mut app, &mut terminal);
    let sel0 = match &app.modal {
        Some(Modal::Emoji(p)) => p.selected,
        _ => unreachable!(),
    };
    app.on_event(ctrl('u'));
    type_text(&mut app, "heart");
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Right));
    let sel1 = match &app.modal {
        Some(Modal::Emoji(p)) => p.selected,
        _ => unreachable!(),
    };
    assert_eq!(sel1, sel0 + 1);
    app.on_event(key(KeyCode::Left));
    // Now use Alt-B / Delete / click-to-place on "heart".
    let (col, row) = find(&terminal, "heart");
    app.on_event(click(col + 2, row)); // he|art
    app.on_event(key(KeyCode::Delete)); // he|rt
    match &app.modal {
        Some(Modal::Emoji(p)) => assert_eq!(p.query, "hert"),
        other => panic!("unexpected modal: {other:?}"),
    }
    let _ = before_sel;
}
