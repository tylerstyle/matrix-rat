use crate::app::fs_query::PendingKeysStat;
use crate::app::inventory::{extra_sweep_fixtures, fixtures};
use crate::app::text_field::TextKind;
use crate::app::text_field::focused::{Focused, LineTarget, Target};
use crate::app::text_field::tests::cases::{cases, lines};
use crate::app::text_field::tests::{demo, draw_at, edit, press};
use crate::devices::KeysStage;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton};
use crate::modal::Modal;
use crate::platform::Platform;
use crate::ui::hit::HitId;

/// What tells of the fields (`focused_text`) and what finds them (`line_mut`) are two lists of
/// the same windows. In every window they speak of the same field, and a secret is one in both.
#[test]
fn the_field_that_is_told_is_the_one_that_is_changed() {
    let mut told = 0;
    let windows = fixtures().into_iter().chain(extra_sweep_fixtures());
    let windows = windows
        .map(|window| (window.name, window.setup))
        .chain(cases().into_iter().map(|case| (case.label, case.setup)));
    for (name, setup) in windows {
        for platform in [Platform::Terminal, Platform::Browser] {
            let (mut app, _commands) = demo();
            app.set_platform(platform);
            setup(&mut app);
            told += usize::from(matches!(app.focused_text(), Some(Focused::Line { .. })));
            assert_eq!(app.lost_line(), None, "{name}, {platform:?}");
        }
    }
    assert!(told > 2 * cases().len(), "only {told} fields were seen");
}

/// While the file with the keys is looked at, neither its name nor its passphrase changes: the
/// answer would be about another file. No key does it, so nothing else does.
#[test]
fn nothing_is_put_in_while_the_key_file_is_looked_at() {
    let looking = || {
        Some(PendingKeysStat {
            id: 1,
            started_at: crate::time::Instant::now(),
            modal_gen: 0,
            path: "keys.txt".into(),
        })
    };
    let mut looked = 0;
    for case in lines() {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        let Some(Modal::Keys(popup)) = &app.modal else {
            continue;
        };
        match popup.stage {
            KeysStage::Export(_) => app.fs_queries.export_stat = looking(),
            KeysStage::Import(_) => app.fs_queries.import_stat = looking(),
            _ => continue,
        }
        looked += 1;
        let what = case.label;
        assert!(app.text_focus().is_none(), "{what}: a phone is offered it");
        edit(&mut app, "by a phone", 0);
        app.on_event(InputEvent::Paste("pasted".to_owned()));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('7'),
            KeyModifiers::NONE,
        )));
        app.fs_queries.export_stat = None;
        app.fs_queries.import_stat = None;
        let field = app.text_focus().expect(what);
        assert_eq!(field.text(), case.text, "{what}");
    }
    assert_eq!(looked, 5);
}

/// A click in a field puts the caret at the letter under it. One wide letter takes two columns,
/// and one dot where the field shows dots: the recovery key can be read, a password cannot.
#[test]
fn a_click_counts_dots_where_dots_are_shown() {
    let mut masked = [0, 0];
    for case in lines() {
        let TextKind::Secret { masked: dots, .. } = case.kind else {
            continue;
        };
        let what = case.label;
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        edit(&mut app, "\u{8c4a}\u{8c4a}\u{8c4a}", 0);
        draw_at(&mut app, 110, 50);
        let Some(Target::Line(LineTarget::Input(target))) = app.text_target() else {
            panic!("{what}: no field has the keys");
        };
        let field = app.hits.rect_of(HitId::Input(target)).expect(what);
        press(&mut app, MouseButton::Left, (field.x + 2, field.y));
        let letters = if dots { 2 } else { 1 };
        let caret = app.text_focus().expect(what).cursor();
        assert_eq!(caret, letters * '\u{8c4a}'.len_utf8(), "{what}");
        masked[usize::from(dots)] += 1;
    }
    assert!(masked[0] >= 2 && masked[1] >= 6, "{masked:?}");
}
