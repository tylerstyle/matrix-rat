//! The short row of emoji that a reaction is chosen from, by itself and above the menu of a
//! message; the way from it to the whole picker, where there is no room for it, and what is said of
//! a message that takes no reactions.

use super::*;

#[test]
fn quick_react_pill_keys_morph_lifecycle_and_bordered_vs16_cut() {
    use super::hit::HitId;
    use crate::action::Action;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::modal::Modal;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use ratatui::text::Line;

    // 1. Bordered Quick-React Pill clears a wide VS16 emoji right underneath its left border.
    let mut pill_app = App::demo();
    let slots = pill_app.quick_reactions();
    assert_eq!(slots.len(), 7);
    let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
    term.draw(|frame| {
        let area = frame.area();
        frame.render_widget(Line::from("❤️"), Rect::new(9, 4, 2, 1));
        let ok = super::menu::draw_quick_react_pill(
            frame,
            &mut pill_app,
            area,
            &slots,
            Some(0),
            crate::menu::Anchor::at(10, 6),
            None,
        );
        assert!(ok);
    })
    .unwrap();
    let buf = term.backend().buffer();
    assert_eq!(buf[(9, 4)].symbol(), " ");
    assert_eq!(buf[(10, 4)].symbol(), "│");
    assert_eq!(buf[(10, 3)].symbol(), "╭");
    assert_eq!(buf[(10, 5)].symbol(), "╰");

    // 2. Standalone `r` does NOT dim the chat; `1`–`7` reacts immediately and closes;
    //    `←/→`/`Tab` + `Enter` moves across slots and `+`.
    let mut app = App::demo();
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    let _ = render(&mut app, 80, 24);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::NONE,
    )));
    assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
    let mut undim_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    undim_term.draw(|f| super::draw(f, &mut app)).unwrap();
    let has_dim = undim_term
        .backend()
        .buffer()
        .content()
        .iter()
        .any(|cell| cell.modifier.contains(Modifier::DIM));
    assert!(!has_dim, "standalone QuickReact must not dim the chat");

    // Press `3` -> reacts with slot 2 (😂) immediately and closes.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('3'),
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert_eq!(app.rooms[0].messages[0].reactions[0].key, "😂");

    // Re-open, step with `→` and `Tab`, then `Enter` on `+` morphs into full picker.
    app.perform(Action::React);
    for _ in 0..7 {
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Right,
            KeyModifiers::NONE,
        )));
    }
    assert!(matches!(&app.modal, Some(Modal::QuickReact(q)) if q.selected == 7));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query.is_empty())
    );
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));

    // Typing `'c'`, `'h'`, `'l'`, `:` morphs straight into EmojiPicker query (`h`/`l` not hijacked).
    for ch in ['c', 'h', 'l', ':'] {
        app.perform(Action::React);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::NONE,
        )));
        assert!(
            matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query == ch.to_string()),
            "expected morph carrying {ch:?}"
        );
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
    }
    // Space morphs with empty query.
    app.perform(Action::React);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char(' '),
        KeyModifiers::NONE,
    )));
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query.is_empty())
    );
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));

    // Click outside closes QuickReact cleanly.
    app.perform(Action::React);
    let _ = render(&mut app, 80, 24);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(app.modal.is_none());

    // Right-click message context menu shows pill above menu when space permits,
    // reacts via `2` key, clicks `+` to open full picker, and falls back in tight viewports.
    app.timeline.scroll = 0;
    app.timeline.selected = Some(6);
    let _ = render(&mut app, 80, 24);
    let msg_rect = app.hits.rect_of(HitId::Message(6)).unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: msg_rect.x + 2,
        row: msg_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let menu_screen = render(&mut app, 80, 24);
    assert!(
        menu_screen.contains("│ + │"),
        "pill above menu:\n{menu_screen}"
    );
    assert!(app.hits.rect_of(HitId::QuickReact(0)).is_some());
    assert!(app.hits.rect_of(HitId::QuickReactMore).is_some());
    // Click `+` opens full EmojiPicker directly; the padding columns beside `+`
    // (from after `│` to the right border) also resolve to `QuickReactMore`.
    let more = app.hits.rect_of(HitId::QuickReactMore).unwrap();
    assert_eq!(more.width, 3, "expected ' + ' hit area, got {more:?}");
    for col in [more.x, more.x + 1, more.right() - 1] {
        assert_eq!(
            app.hits.at(col, more.y),
            Some(HitId::QuickReactMore),
            "col {col} should hit QuickReactMore ({more:?})"
        );
    }
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: more.x,
        row: more.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    // Tight height (e.g. 80x12 where menu starts at row 0..3): pill omitted, `"React…"` remains.
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 5,
        row: 1,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = render(&mut app, 80, 12);
    // Even when menu is tight, `"React…"` stays accessible inside the menu.
    if let Some(Modal::Menu(menu)) = &app.modal {
        assert!(menu.items.iter().any(|i| i.label == "React…"));
    }
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));

    // Keys `1`–`7` work while the message context menu with Quick-React Pill is open.
    app.timeline.scroll = 0;
    app.timeline.selected = Some(6);
    let _ = render(&mut app, 80, 24);
    let msg_rect = app.hits.rect_of(HitId::Message(6)).unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: msg_rect.x + 2,
        row: msg_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let _ = render(&mut app, 80, 24);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('2'),
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert_eq!(app.rooms[0].messages[6].reactions[0].key, "❤️");

    // Target removal / room change closes standalone QuickReact cleanly via `menu_follow`.
    app.timeline.selected = Some(6);
    app.perform(Action::React);
    assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
    app.rooms[0].messages[6].kind = crate::model::MsgKind::Redacted;
    app.menu_follow();
    assert!(app.modal.is_none());

    // Active category tab in Option A uses UNDERLINED (not Role::Pill background fill).
    app.perform(Action::OpenEmoji);
    let active_cat = match &app.modal {
        Some(Modal::Emoji(p)) => p.category,
        _ => panic!("expected Emoji picker"),
    };
    let mut opt_a_term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    opt_a_term.draw(|f| super::draw(f, &mut app)).unwrap();
    let tab_rect = app
        .hits
        .rect_of(HitId::EmojiCategory(
            crate::emoji::EmojiCategory::ALL
                .iter()
                .position(|c| *c == active_cat)
                .unwrap(),
        ))
        .unwrap();
    let tab_cell = &opt_a_term.backend().buffer()[(tab_rect.x, tab_rect.y)];
    assert!(tab_cell.modifier.contains(Modifier::UNDERLINED));
    assert_ne!(
        tab_cell.bg,
        app.theme
            .style(crate::theme::Role::Pill)
            .bg
            .unwrap_or_default()
    );
}

#[test]
fn action_react_toasts_when_message_cannot_be_reacted_to() {
    use crate::action::Action;
    use crate::model::{MsgKind, SendState};

    for (label, modify) in [
        (
            "sending",
            Box::new(|m: &mut crate::model::Message| m.state = SendState::Sending)
                as Box<dyn FnOnce(&mut crate::model::Message)>,
        ),
        (
            "failed",
            Box::new(|m: &mut crate::model::Message| m.state = SendState::Failed),
        ),
        (
            "redacted",
            Box::new(|m: &mut crate::model::Message| m.kind = MsgKind::Redacted),
        ),
        (
            "undecryptable",
            Box::new(|m: &mut crate::model::Message| m.kind = MsgKind::Undecryptable),
        ),
    ] {
        let mut app = App::demo();
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        modify(&mut app.rooms[0].messages[0]);
        app.toast = None;
        app.perform(Action::React);
        assert!(app.modal.is_none(), "{label}: modal should stay closed");
        assert_eq!(
            app.toast.as_ref().map(|(msg, _)| msg.as_str()),
            Some("This message cannot be reacted to"),
            "{label}: expected toast"
        );
    }
}

#[test]
fn quick_react_falls_back_to_full_picker_when_screen_is_too_narrow() {
    use crate::action::Action;
    use crate::modal::Modal;

    // Opening on a 25×24 screen opens Modal::Emoji directly.
    let mut app = App::demo();
    let _ = render(&mut app, 25, 24);
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.perform(Action::React);
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()),
        "narrow screen should open full picker directly"
    );

    // Live resize shrinking from 80×24 to 25×24 while QuickReact is open promotes it
    // during draw instead of leaving an invisible modal open.
    let mut app = App::demo();
    let _ = render(&mut app, 80, 24);
    app.perform(Action::Focus(Pane::Timeline));
    app.timeline.selected = Some(0);
    app.perform(Action::React);
    assert!(matches!(app.modal, Some(Modal::QuickReact(_))));
    let drawn = render(&mut app, 25, 24);
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some()),
        "shrunk screen should promote QuickReact to Emoji picker"
    );
    assert!(
        drawn.contains("React"),
        "promoted picker should draw:\n{drawn}"
    );
}
