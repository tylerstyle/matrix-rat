//! The Send button beside the message field, which a phone has: how it looks with and without
//! something to send, how large it is, and where a tap sends.

use super::*;

#[test]
fn phone_send_block_layout_styles_hits_and_snapshots() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::keybar::BarKey;
    use crate::theme::{Role, Theme};
    use crate::ui::hit::HitId;
    use ratatui::style::Modifier;

    let click = |app: &mut App, col: u16, row: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let make_phone = |theme_name: &str| {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app.theme = Theme::builtin(theme_name).expect("builtin theme");
        app
    };

    for (suffix, theme_name) in [("dark", "rat-dark"), ("light", "rat-light")] {
        // 1. 41x23 with a draft (enabled: filled Pill accent + on-accent bold ➤).
        let mut app = make_phone(theme_name);
        app.composer.set_text("Hello there");
        let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
        term.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        let box_r = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        assert_eq!(send_r.width, 6);
        assert_eq!(send_r.height, 3);
        assert_eq!(send_r.x, box_r.right() + 1);
        assert_eq!(send_r.bottom(), box_r.bottom());
        assert!(app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        let pill = app.theme.style(Role::Pill);
        for y in send_r.y..send_r.bottom() {
            for x in send_r.x..send_r.right() {
                let cell = &term.backend().buffer()[(x, y)];
                assert_eq!(cell.bg, pill.bg.unwrap());
                assert_eq!(cell.fg, pill.fg.unwrap());
                assert!(cell.modifier.contains(Modifier::BOLD));
            }
        }
        assert_eq!(
            term.backend().buffer()[(send_r.x + 2, send_r.y + 1)].symbol(),
            super::composer::SEND_GLYPH
        );
        insta::assert_snapshot!(
            format!("phone_send_block_draft_41_{suffix}"),
            render(&mut app, 41, 23)
        );

        // 2. 41x23 empty draft (disabled: muted surface_high fill + muted ➤).
        let mut empty = make_phone(theme_name);
        let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
        term.draw(|frame| super::draw(frame, &mut empty)).unwrap();
        let send_r = empty.hits.rect_of(HitId::ComposerSend).unwrap();
        let surface_bg = empty.theme.style(Role::MessageSelected).bg.unwrap();
        let disabled_fg = super::composer::disabled_send_fg(&empty.theme, surface_bg).unwrap();
        for y in send_r.y..send_r.bottom() {
            for x in send_r.x..send_r.right() {
                let cell = &term.backend().buffer()[(x, y)];
                assert_eq!(cell.bg, surface_bg);
                assert_eq!(cell.fg, disabled_fg);
                assert!(!cell.modifier.contains(Modifier::BOLD));
            }
        }
        insta::assert_snapshot!(
            format!("phone_send_block_empty_41_{suffix}"),
            render(&mut empty, 41, 23)
        );

        // 3. 41x23 with a 3-line draft: box grows to 5 rows, Send block stays 3 rows
        //    tall aligned to the bottom of the box.
        let mut multi = make_phone(theme_name);
        multi.composer.set_text("Line one\nLine two\nLine three");
        let view = render(&mut multi, 41, 23);
        let box_r = multi.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
        let send_r = multi.hits.rect_of(HitId::ComposerSend).unwrap();
        assert_eq!(box_r.height, 5, "3-line draft box should be 5 rows tall");
        assert_eq!(send_r.height, 3, "Send block must stay 3 rows tall");
        assert_eq!(
            send_r.bottom(),
            box_r.bottom(),
            "Send block must align to bottom of multi-line box"
        );
        assert_eq!(send_r.y, box_r.y + 2);
        insta::assert_snapshot!(format!("phone_send_block_multiline_41_{suffix}"), view);

        // 4. 41x23 with Command palette open: Send block dimmed with composer under
        //    backdrop; key bar keeps the palette key (≡) on the left and Pst on the right.
        let mut pal = make_phone(theme_name);
        pal.composer.set_text("Hello there");
        pal.perform(Action::OpenPalette);
        let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
        term.draw(|frame| super::draw(frame, &mut pal)).unwrap();
        assert!(pal.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        assert!(
            !pal.is_composer_send_hit(37, 20),
            "Send block must not be live under a popup"
        );
        assert_eq!(pal.hits.at(37, 20), Some(HitId::Backdrop));
        assert!(
            !term.backend().buffer()[(37, 20)]
                .modifier
                .contains(Modifier::DIM),
            "browser Send block must not use per-cell Modifier::DIM under a popup"
        );
        assert!(
            pal.backdrop_dim().iter().any(|r| r.contains(37, 20)),
            "Send block must be covered by browser backdrop dim under a popup"
        );
        insta::assert_snapshot!(
            format!("phone_send_block_palette_41_{suffix}"),
            render(&mut pal, 41, 23)
        );

        // 5. 36x23: 6-col Send block, every key with "≡", "Ctl" and 2-cell tiles.
        let mut w36 = make_phone(theme_name);
        w36.composer.set_text("Hello");
        let view36 = render(&mut w36, 36, 23);
        let send36 = w36.hits.rect_of(HitId::ComposerSend).unwrap();
        assert_eq!(send36.width, 6);
        assert_eq!(send36.height, 3);
        assert!(view36.contains("≡ Esc Tab Ctl Alt  ↵  ←  ↑  ↓  → Pst"));
        assert!(w36.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
        insta::assert_snapshot!(format!("phone_send_block_36_{suffix}"), view36);
    }

    // Below 36 columns (35x23): Send block narrows to 5 cells (never smaller).
    let mut w35 = make_phone("rat-dark");
    w35.composer.set_text("Hi");
    let _ = render(&mut w35, 35, 23);
    let send35 = w35.hits.rect_of(HitId::ComposerSend).unwrap();
    assert_eq!(send35.width, 5);
    assert_eq!(send35.height, 3);

    // Hit tests: whole block sends; box focuses composer; works with Timeline focused;
    // empty draft does nothing; waiting attachment enables Send.
    let mut hit_app = make_phone("rat-dark");
    hit_app.composer.set_text("Send from corner");
    let _ = render(&mut hit_app, 41, 23);
    let send_r = hit_app.hits.rect_of(HitId::ComposerSend).unwrap();
    let before_msgs = hit_app.room().unwrap().messages.len();
    // Tap bottom-right corner of the Send block.
    click(&mut hit_app, send_r.right() - 1, send_r.bottom() - 1);
    assert!(hit_app.composer.is_empty());
    assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 1);

    // Empty draft: tapping Send block does nothing.
    let _ = render(&mut hit_app, 41, 23);
    click(&mut hit_app, send_r.x + 3, send_r.y + 1);
    assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 1);

    // Works with Timeline focused too, and tapping the box focuses Composer without sending.
    hit_app.composer.set_text("From timeline");
    hit_app.focus = Pane::Timeline;
    let _ = render(&mut hit_app, 41, 23);
    let box_r = hit_app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    let send_r = hit_app.hits.rect_of(HitId::ComposerSend).unwrap();
    assert!(hit_app.is_composer_send_hit(send_r.x, send_r.y));
    assert!(!hit_app.is_composer_send_hit(box_r.x + 2, box_r.y + 1));
    click(&mut hit_app, box_r.x + 2, box_r.y + 1);
    assert_eq!(hit_app.focus, Pane::Composer);
    assert_eq!(hit_app.composer.text(), "From timeline");

    hit_app.focus = Pane::Timeline;
    let _ = render(&mut hit_app, 41, 23);
    click(&mut hit_app, send_r.x + 3, send_r.y + 1);
    assert!(hit_app.composer.is_empty());
    assert_eq!(hit_app.room().unwrap().messages.len(), before_msgs + 2);

    // Terminal and desktop-browser layouts never draw the Send block.
    let mut desktop = App::demo();
    desktop.set_platform(crate::platform::Platform::Browser);
    desktop.set_key_bar(false);
    let _ = render(&mut desktop, 80, 24);
    assert!(desktop.hits.rect_of(HitId::ComposerSend).is_none());

    let mut terminal = App::demo();
    terminal.set_platform(crate::platform::Platform::Terminal);
    let _ = render(&mut terminal, 41, 23);
    assert!(terminal.hits.rect_of(HitId::ComposerSend).is_none());
}
