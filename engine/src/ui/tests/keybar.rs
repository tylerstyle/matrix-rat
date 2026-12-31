//! The row of keys that a phone has on screen (Esc, Tab, Ctrl, the arrows, Paste): where it stands,
//! what of it is left on a low screen, and that each of its cells takes a tap, and what most of them
//! do then.

use super::*;

#[test]
fn phone_keybar_snapshots() {
    use crate::lineedit::LineEdit;
    use crate::manage::{InfoPopup, NewPopup, SettingSubview, Stage as NewStage};
    use crate::matrix::{RoomDetails, RoomSettingsPower, UserMatch};
    use crate::modal::Modal;

    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    insta::assert_snapshot!("phone_keybar_chat", render(&mut app, 40, 20));
    insta::assert_snapshot!("phone_keybar_narrow_36", render(&mut app, 36, 20));

    // Short chat viewport (landscape + keyboard + multi-line draft): key bar does not
    // fit above the composer and falls back cleanly above the status line (M2).
    app.composer.set_text("line 1\nline 2\nline 3\nline 4");
    insta::assert_snapshot!("phone_keybar_short_40x8", render(&mut app, 40, 8));
    app.composer.take();

    // No-composer view (narrow room list): key bar sits directly above the status line.
    app.perform(Action::Focus(Pane::Sidebar));
    insta::assert_snapshot!("phone_keybar_rooms", render(&mut app, 40, 20));

    // Settings overlay (no text focus): key bar sits directly above the status line
    // with its 10 fixed keys and an inert Pst.
    app.perform(Action::OpenSettings);
    insta::assert_snapshot!("phone_keybar_settings", render(&mut app, 40, 20));
    app.modal = None;

    // Narrow 36-col phone with popups whose buttons have long labels ("Start chat",
    // "Open profile", "Create local"): the key bar keeps every key (L2).
    let start_chat = NewPopup::new(NewStage::Direct);
    app.modal = Some(Modal::New(Box::new(start_chat)));
    insta::assert_snapshot!("phone_keybar_long_start_chat_36", render(&mut app, 36, 20));

    let mut open_profile = NewPopup::new(NewStage::Direct);
    open_profile.user.set("@bo");
    open_profile.user_results.push(UserMatch {
        user_id: "@bob:example.org".into(),
        display_name: Some("Bob".into()),
        avatar: None,
    });
    open_profile.go_user_search(crate::lists::Move::Down);
    app.modal = Some(Modal::New(Box::new(open_profile)));
    insta::assert_snapshot!(
        "phone_keybar_long_open_profile_36",
        render(&mut app, 36, 20)
    );

    let room = app.rooms[0].clone();
    let mut info = InfoPopup::new(&room.id, &room.name, room.kind);
    info.details = Some(RoomDetails {
        settings_power: RoomSettingsPower {
            can_aliases: true,
            ..RoomSettingsPower::default()
        },
        ..RoomDetails::default()
    });
    info.on_top = crate::manage::OnTop::Page(SettingSubview::Addresses {
        input: LineEdit::new(),
        focus: 0,
        selected: 0,
        error: None,
        notice: None,
    });
    app.modal = Some(Modal::RoomInfo(Box::new(info)));
    insta::assert_snapshot!(
        "phone_keybar_long_create_local_36",
        render(&mut app, 36, 20)
    );
}

#[test]
fn phone_keybar_hits_latch_submit_and_browser_paste() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::keybar::{BarKey, LatchState};
    use crate::ui::hit::HitId;

    let click_at = |app: &mut App, x: u16, y: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    };

    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    let _ = render(&mut app, 40, 20);

    // Key bar sits in a 3-row band with 1 inert blank row above and 1 below above the
    // composer box; fixed keys + Paste are on the bar while composer's Send moves to
    // the 6x3 Send block right of the composer box.
    let composer_rect = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    let text_rect = app.text_focus_rect().unwrap();
    assert!(text_rect.1 >= composer_rect.y && text_rect.1 < composer_rect.bottom());
    for key in BarKey::FIXED.into_iter().chain([BarKey::Paste]) {
        let r = app
            .hits
            .rect_of(HitId::KeyBar(key))
            .unwrap_or_else(|| panic!("missing HitId::KeyBar({key:?}) at 40 cols"));
        assert_eq!(r.height, 3, "{key:?} should span 3 rows");
        assert_eq!(
            r.bottom() + 1,
            composer_rect.y,
            "{key:?} should sit above 1-row bottom margin above composer"
        );
        assert_eq!(app.key_bar_hit(r.x, r.y), Some(key));
        assert_eq!(app.key_bar_hit(r.x, r.y + 1), Some(key));
        assert_eq!(app.key_bar_hit(r.x, r.y + 2), Some(key));
    }
    let send_block = app.hits.rect_of(HitId::ComposerSend).unwrap();
    assert_eq!(send_block.width, 6);
    assert_eq!(send_block.height, 3);
    assert_eq!(send_block.x, composer_rect.right() + 1);
    assert_eq!(send_block.bottom(), composer_rect.bottom());

    // Ctrl taps toggle Off <-> Latched; long-press locks with a toast; tap releases.
    let ctrl_r = app.hits.rect_of(HitId::KeyBar(BarKey::Ctrl)).unwrap();
    click_at(&mut app, ctrl_r.x, ctrl_r.y);
    assert_eq!(app.key_bar_latch().ctrl, LatchState::Latched);
    click_at(&mut app, ctrl_r.x, ctrl_r.y);
    assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
    app.long_press_bar_key(BarKey::Ctrl);
    assert_eq!(app.key_bar_latch().ctrl, LatchState::Locked);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Ctrl is locked: tap Ctrl to release")
    );
    click_at(&mut app, ctrl_r.x, ctrl_r.y);
    assert_eq!(app.key_bar_latch().ctrl, LatchState::Off);
    app.long_press_bar_key(BarKey::Alt);
    assert_eq!(app.key_bar_latch().alt, LatchState::Locked);
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Alt is locked: tap Alt to release")
    );
    let alt_r = app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
    click_at(&mut app, alt_r.x, alt_r.y);
    assert_eq!(app.key_bar_latch().alt, LatchState::Off);

    // Send block submits the composer draft.
    app.composer.insert("hello phone");
    let _ = render(&mut app, 40, 20);
    let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
    click_at(&mut app, send_r.x, send_r.y);
    assert!(app.composer.is_empty());

    // ☰ opens the command palette, keeps the key bar directly above "3 Message" with
    // "Run" (composer keeps its full box and bottom border at the exact same rows),
    // dims & backdrops the composer and status line (M4), updates text_focus_rect,
    // and Esc on the key bar closes it.
    let _ = render(&mut app, 40, 20);
    let composer_before_popup = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    let pal_r = app.hits.rect_of(HitId::KeyBar(BarKey::Palette)).unwrap();
    click_at(&mut app, pal_r.x, pal_r.y);
    assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));
    {
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        // Composer and status line are dimmed via the browser's single-layer backdrop
        // overlay (not per-cell Modifier::DIM) and covered by HitId::Backdrop while a
        // popup is open; composer keeps its bottom border row directly above status.
        assert!(
            !terminal.backend().buffer()[(0, 19)]
                .modifier
                .contains(ratatui::style::Modifier::DIM),
            "browser status line must not use per-cell Modifier::DIM under a popup"
        );
        assert!(
            !terminal.backend().buffer()[(0, 18)]
                .modifier
                .contains(ratatui::style::Modifier::DIM),
            "browser composer bottom border must not use per-cell Modifier::DIM under a popup"
        );
        assert!(
            app.backdrop_dim().iter().any(|r| r.contains(0, 19)),
            "status line must be covered by browser backdrop dim under a popup"
        );
        assert!(
            app.backdrop_dim().iter().any(|r| r.contains(0, 18)),
            "composer bottom border must be covered by browser backdrop dim under a popup"
        );
        assert_eq!(
            terminal.backend().buffer()[(0, 18)].symbol(),
            "╰",
            "composer must keep its bottom border row under a popup"
        );
        assert_eq!(app.hits.at(35, 19), Some(HitId::Backdrop));
        assert_eq!(
            app.hits.at(5, composer_before_popup.y + 1),
            Some(HitId::Backdrop)
        );
        // Composer stayed at the exact same y coordinate (no jump).
        assert_eq!(
            app.composer_view.area.y,
            composer_before_popup.y + 1,
            "composer must not jump when a popup opens"
        );
        // Key bar itself is NOT dimmed under a popup.
        let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
        assert!(
            !terminal.backend().buffer()[(esc_r.x, esc_r.y)]
                .modifier
                .contains(ratatui::style::Modifier::DIM),
            "key bar must stay bright under a popup"
        );
        assert!(
            !app.backdrop_dim()
                .iter()
                .any(|r| r.contains(esc_r.x, esc_r.y)),
            "key bar must stay uncovered by browser backdrop dim under a popup"
        );
    }
    let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    assert_eq!(
        esc_r.bottom() + 1,
        composer_before_popup.y,
        "overlay key bar must stay above 1-row margin above the composer box"
    );
    assert!(app.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_some());
    assert!(app.text_focus_rect().is_some());

    // Tapping the status line ("F3 rat-dark") closes the palette via Backdrop and
    // never cycles the theme underneath (M4).
    let theme_before = app.theme.name.clone();
    click_at(&mut app, 35, 19);
    assert!(
        app.modal.is_none(),
        "status-line backdrop tap closes palette"
    );
    assert_eq!(
        app.theme.name, theme_before,
        "status-line tap under popup must not trigger F3 theme cycle"
    );

    // With Login open, tapping the status line neither closes Login nor triggers F3.
    app.modal = Some(crate::modal::Modal::Login(crate::modal::LoginForm::new(
        None,
    )));
    let _ = render(&mut app, 40, 20);
    assert_eq!(app.hits.at(35, 19), Some(HitId::Backdrop));
    click_at(&mut app, 35, 19);
    assert!(matches!(app.modal, Some(crate::modal::Modal::Login(_))));
    assert_eq!(app.theme.name, theme_before);
    app.modal = None;

    // Tapping a disabled Send block does not consume a one-shot Ctrl/Alt latch (N3).
    let _ = render(&mut app, 40, 20);
    let ctrl_r = app.hits.rect_of(HitId::KeyBar(BarKey::Ctrl)).unwrap();
    let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
    click_at(&mut app, ctrl_r.x, ctrl_r.y);
    assert_eq!(app.key_bar_latch().ctrl, LatchState::Latched);
    click_at(&mut app, send_r.x, send_r.y);
    assert_eq!(
        app.key_bar_latch().ctrl,
        LatchState::Latched,
        "disabled Send block must not consume a one-shot Ctrl latch"
    );
    app.set_key_bar_latch(crate::keybar::ModifierLatch::default());

    // Send block is drawn muted when the composer is empty (doing nothing on click)
    // and highlighted with Pill once there is text to send.
    {
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        let send_col = send_r.x + (send_r.width - 1) / 2;
        let send_row = send_r.y + send_r.height / 2;
        let surface_bg = app
            .theme
            .style(crate::theme::Role::MessageSelected)
            .bg
            .unwrap();
        let expected_fg = super::composer::disabled_send_fg(&app.theme, surface_bg).unwrap();
        assert_eq!(
            terminal.backend().buffer()[(send_col, send_row)].fg,
            expected_fg
        );
        assert_eq!(
            terminal.backend().buffer()[(send_col, send_row)].symbol(),
            super::composer::SEND_GLYPH
        );
        app.composer.set_text("hi");
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
        let send_col = send_r.x + (send_r.width - 1) / 2;
        let send_row = send_r.y + send_r.height / 2;
        let pill = app.theme.style(crate::theme::Role::Pill);
        assert_eq!(
            terminal.backend().buffer()[(send_col, send_row)].bg,
            pill.bg.unwrap()
        );
        assert_eq!(
            terminal.backend().buffer()[(send_col, send_row)].fg,
            pill.fg.unwrap()
        );
        app.composer.take();
    }

    // Releasing a splitter drag over a key-bar cell must not be swallowed (L5).
    let _ = render(&mut app, 100, 24);
    let split_r = app.hits.rect_of(HitId::Splitter).unwrap();
    let kb_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let width_before = app.sidebar.width;
    click_at(&mut app, split_r.x, split_r.y);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: split_r.x + 4,
        row: split_r.y,
        modifiers: KeyModifiers::NONE,
    }));
    let width_dragged = app.sidebar.width;
    assert_ne!(
        width_dragged, width_before,
        "splitter drag should resize sidebar"
    );
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: kb_r.x,
        row: kb_r.y,
        modifiers: KeyModifiers::NONE,
    }));
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: split_r.x + 12,
        row: split_r.y,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(
        app.sidebar.width, width_dragged,
        "MouseUp over a key-bar cell must still end a splitter drag"
    );

    // Composer menu Paste is offered only on coarse-pointer browsers (phones), never on
    // desktop browsers even when mr.keybar=always (L3).
    let _ = render(&mut app, 40, 20);
    let c = app.hits.rect_of(HitId::ComposerText).unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: c.x,
        row: c.y,
        modifiers: KeyModifiers::NONE,
    }));
    let has_paste_desktop = matches!(
        &app.modal,
        Some(crate::modal::Modal::Menu(m)) if m.items.iter().any(|i| i.label == "Paste")
    );
    assert!(
        !has_paste_desktop,
        "desktop browser composer menu must not include Paste"
    );
    app.modal = None;

    app.set_coarse_pointer(true);
    let _ = render(&mut app, 40, 20);
    let c = app.hits.rect_of(HitId::ComposerText).unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: c.x,
        row: c.y,
        modifiers: KeyModifiers::NONE,
    }));
    let has_paste_phone = matches!(
        &app.modal,
        Some(crate::modal::Modal::Menu(m)) if m.items.iter().any(|i| i.label == "Paste")
    );
    assert!(
        has_paste_phone,
        "coarse-pointer browser composer menu must include Paste"
    );
    app.on_event(key(KeyCode::Enter));
    assert!(
        app.take_os_requests()
            .iter()
            .any(|r| matches!(r, crate::app::OsRequest::ReadClipboard { .. }))
    );
}

#[test]
fn phone_keybar_v2_order_spaced_arrows_hits_and_snapshots() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::keybar::BarKey;
    use crate::modal::{Modal, RecoveryForm};
    use crate::ui::hit::HitId;
    use ratatui::layout::Rect;

    let click = |app: &mut App, col: u16, row: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(true);
        app
    };

    // Snapshots at 41 and 36 cols: composer active, recovery key active, timeline focused.
    for width in [41u16, 36] {
        let mut comp = make_phone();
        comp.composer.set_text("Hello there");
        let comp_view = render(&mut comp, width, 23);
        insta::assert_snapshot!(format!("phone_keybar_v2_composer_{width}"), comp_view);

        let mut rec = make_phone();
        rec.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let rec_view = render(&mut rec, width, 23);
        insta::assert_snapshot!(format!("phone_keybar_v2_recovery_{width}"), rec_view);

        let mut tl = make_phone();
        tl.focus = Pane::Timeline;
        let tl_view = render(&mut tl, width, 23);
        assert!(
            tl.hits.rect_of(HitId::KeyBar(BarKey::Paste)).is_none(),
            "no Paste key when Timeline focused at {width} cols"
        );
        insta::assert_snapshot!(format!("phone_keybar_v2_timeline_{width}"), tl_view);
    }

    // Snapshot at 60 cols one-pane (5x3 arrows + flush-right Paste).
    let mut comp60 = make_phone();
    comp60.sidebar.hidden = true;
    comp60.composer.set_text("Hello there");
    let comp60_view = render(&mut comp60, 60, 23);
    insta::assert_snapshot!("phone_keybar_v2_composer_60", comp60_view);

    // Hit tests at 54, 48, 41, and 36 cols: order ☰ < Esc < Tab < Ctrl < Alt < ↵ < ← < ↑ < ↓ <
    // → < Paste, every tile's area and gap splits (no dead zone, no overlap), 3-row hit
    // height, and Right vs Paste / Esc tap isolation.
    for width in [54u16, 48, 41, 36] {
        let mut app = make_phone();
        app.sidebar.hidden = true;
        app.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let _ = render(&mut app, width, 23);
        let order = [
            BarKey::Palette,
            BarKey::Esc,
            BarKey::Tab,
            BarKey::Ctrl,
            BarKey::Alt,
            BarKey::Enter,
            BarKey::Left,
            BarKey::Up,
            BarKey::Down,
            BarKey::Right,
            BarKey::Paste,
        ];
        let rects: Vec<(BarKey, Rect)> = order
            .iter()
            .map(|&k| (k, app.hits.rect_of(HitId::KeyBar(k)).expect("bar key hit")))
            .collect();
        for (k, r) in &rects {
            assert_eq!(r.height, 3, "{k:?} must have 3-row hit rect at {width}");
        }
        for pair in rects.windows(2) {
            assert!(
                pair[0].1.right() <= pair[1].1.x,
                "order/non-overlap failed at {width}: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
        // No dead zone across the tiles (Enter -> Left -> Up -> Down -> Right).
        for pair in rects[5..=9].windows(2) {
            assert_eq!(
                pair[0].1.right(),
                pair[1].1.x,
                "tile gap must split with no dead zone at {width}: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
        // Clicking the Paste hit area (including its bottom row & left edge) requests
        // clipboard read and NEVER closes the Recovery dialog!
        let esc_r = rects[1].1;
        let right_r = rects[9].1;
        let paste_r = rects[10].1;
        // 48 columns leave 4 free cells between → and Pst (wider gaps are not split).
        if width != 48 {
            assert_eq!(right_r.right(), paste_r.x);
        }
        click(&mut app, paste_r.x, paste_r.bottom() - 1);
        assert!(
            matches!(app.modal, Some(Modal::Recovery(_))),
            "tapping Paste must not close Recovery at {width}"
        );
        assert!(matches!(
            app.take_os_requests().as_slice(),
            [crate::app::OsRequest::ReadClipboard { .. }]
        ));
        // Clicking Esc closes the Recovery dialog.
        click(&mut app, esc_r.x, esc_r.y + 1);
        assert!(
            app.modal.is_none(),
            "tapping Esc must close Recovery at {width}"
        );

        // Every arrow cell moves the cursor cleanly when editing composer text.
        app.composer.set_text("line1\nline2");
        let _ = render(&mut app, width, 23);
        let left_r = app.hits.rect_of(HitId::KeyBar(BarKey::Left)).unwrap();
        let right_r = app.hits.rect_of(HitId::KeyBar(BarKey::Right)).unwrap();
        let up_r = app.hits.rect_of(HitId::KeyBar(BarKey::Up)).unwrap();
        let down_r = app.hits.rect_of(HitId::KeyBar(BarKey::Down)).unwrap();
        let c0 = app.composer.cursor();
        click(&mut app, left_r.x, left_r.y);
        assert_eq!(app.composer.cursor(), c0 - 1, "Left at {width}");
        click(&mut app, right_r.right() - 1, right_r.y + 2);
        assert_eq!(app.composer.cursor(), c0, "Right at {width}");
        click(&mut app, up_r.x, up_r.y + 1);
        assert!(app.composer.cursor() < 6, "Up moved to line 1 at {width}");
        click(&mut app, down_r.right() - 1, down_r.y);
        assert!(
            app.composer.cursor() >= 6,
            "Down moved to line 2 at {width}"
        );
    }
}

#[test]
fn phone_keybar_32b_margins_degradation_and_terminal_untouched() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::keybar::BarKey;
    use crate::platform::Platform;
    use crate::theme::Role;
    use crate::ui::hit::HitId;

    let click = |app: &mut App, col: u16, row: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };

    // 1. Inert top_margin & bot_margin rows on 41x23 chat: blank Role::Text, HitId::Overlay
    //    across every column, and tapping them never changes focus, composer, or triggers Send.
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_key_bar(true);
    app.composer.set_text("Draft");
    app.focus = Pane::Timeline;
    let mut term = Terminal::new(TestBackend::new(41, 23)).unwrap();
    term.draw(|frame| super::draw(frame, &mut app)).unwrap();

    let esc_r = app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let comp_r = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    let send_r = app.hits.rect_of(HitId::ComposerSend).unwrap();
    assert_eq!(esc_r.height, 3);
    let top_margin_y = esc_r.y - 1;
    let bot_margin_y = esc_r.bottom();
    assert_eq!(bot_margin_y + 1, comp_r.y);
    assert_eq!(send_r.width, 6);

    let text_bg = app.theme.style(Role::Text).bg;
    for y in [top_margin_y, bot_margin_y] {
        for x in 0..41u16 {
            let cell = &term.backend().buffer()[(x, y)];
            assert_eq!(cell.symbol(), " ", "margin cell ({x},{y}) must be blank");
            assert_eq!(
                Some(cell.bg),
                text_bg,
                "margin cell ({x},{y}) must use Role::Text bg"
            );
            assert_eq!(
                app.hits.at(x, y),
                Some(HitId::Overlay),
                "margin cell ({x},{y}) must be inert HitId::Overlay"
            );
        }
    }
    // Tapping top_margin above Timeline/KeyBar or bot_margin above Composer/Send does nothing.
    click(&mut app, 20, top_margin_y);
    click(&mut app, send_r.x + 2, bot_margin_y);
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.composer.text(), "Draft");

    // 2. Completion popup anchors above top_margin (never covering top_margin or keybar).
    let mut comp_app = App::demo();
    comp_app.set_platform(Platform::Browser);
    comp_app.set_key_bar(true);
    comp_app.on_event(InputEvent::Edit {
        text: "@al".into(),
        cursor: 3,
    });
    let _ = render(&mut comp_app, 41, 23);
    let esc_r = comp_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let top_margin_y = esc_r.y - 1;
    assert_eq!(comp_app.hits.at(10, top_margin_y), Some(HitId::Overlay));
    assert!(
        matches!(
            comp_app.hits.at(5, top_margin_y - 2),
            Some(HitId::Complete(_))
        ),
        "completion popup should sit cleanly above top_margin"
    );

    // 3. Vertical degradation cascade in chat: (1,3,1) -> (0,3,1) -> (0,3,0) -> (0,1,0) -> bottom.
    let mut deg = App::demo();
    deg.set_platform(Platform::Browser);
    deg.set_key_bar(true);
    // With composer_h = 3 and status_h = 1 (main_h = screen_h - 1):
    // main_h=13 (screen_h=14): composer(3) + FULL(5) + 5 = 13 -> FULL (1,3,1)
    assert_eq!(
        super::select_chat_keybar_band(&deg, true, 41, 13, true, 3, false, 0),
        Some(super::KeybarBand::FULL)
    );
    // main_h=12 (screen_h=13): composer(3) + NO_TOP(4) + 5 = 12 -> NO_TOP (0,3,1)
    assert_eq!(
        super::select_chat_keybar_band(&deg, true, 41, 12, true, 3, false, 0),
        Some(super::KeybarBand::NO_TOP)
    );
    // main_h=11 (screen_h=12): composer(3) + TALL_ONLY(3) + 5 = 11 -> TALL_ONLY (0,3,0)
    assert_eq!(
        super::select_chat_keybar_band(&deg, true, 41, 11, true, 3, false, 0),
        Some(super::KeybarBand::TALL_ONLY)
    );
    // main_h=10 (screen_h=11): composer(3) + COMPACT(1) = 4 < 10 -> COMPACT (0,1,0)
    assert_eq!(
        super::select_chat_keybar_band(&deg, true, 41, 10, true, 3, false, 0),
        Some(super::KeybarBand::COMPACT)
    );
    // main_h=4 (screen_h=5): composer(3) + 1 = 4 (not < 4) -> None (bottom fallback)
    assert_eq!(
        super::select_chat_keybar_band(&deg, true, 41, 4, true, 3, false, 0),
        None
    );
    // Verify rendered keybar height & margins follow each step on screen.
    let _ = render(&mut deg, 41, 14);
    let r14 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let c14 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!((r14.height, c14.y - r14.bottom()), (3, 1));
    assert_eq!(deg.hits.at(10, r14.y - 1), Some(HitId::Overlay));

    let _ = render(&mut deg, 41, 13);
    let r13 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let c13 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!((r13.height, c13.y - r13.bottom()), (3, 1));
    // Row above keybar is timeline bottom border, not Overlay margin.
    assert_ne!(deg.hits.at(10, r13.y - 1), Some(HitId::Overlay));

    let _ = render(&mut deg, 41, 12);
    let r12 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let c12 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!((r12.height, c12.y - r12.bottom()), (3, 0));

    let _ = render(&mut deg, 41, 11);
    let r11 = deg.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    let c11 = deg.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!((r11.height, c11.y - r11.bottom()), (1, 0));

    // 4. Composer-less views: (1, 3, 0) at height >= status_h + 10, (0, 1, 0) when shorter.
    let mut rooms_app = App::demo();
    rooms_app.set_platform(Platform::Browser);
    rooms_app.set_key_bar(true);
    rooms_app.focus = Pane::Sidebar;
    let _ = render(&mut rooms_app, 41, 23);
    let rk23 = rooms_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    assert_eq!(rk23.height, 3);
    assert_eq!(rk23.bottom(), 22);
    assert_eq!(rooms_app.hits.at(10, rk23.y - 1), Some(HitId::Overlay));

    let _ = render(&mut rooms_app, 41, 10);
    let rk10 = rooms_app.hits.rect_of(HitId::KeyBar(BarKey::Esc)).unwrap();
    assert_eq!(rk10.height, 1);
    assert_eq!(rk10.bottom(), 9);

    // 5. Terminal (key_bar == false) is untouched: no KeyBar, no ComposerSend, full composer width.
    let mut terminal_app = App::demo();
    terminal_app.set_platform(Platform::Terminal);
    assert!(!terminal_app.key_bar);
    let _ = render(&mut terminal_app, 41, 23);
    assert!(
        terminal_app
            .hits
            .rect_of(HitId::KeyBar(BarKey::Esc))
            .is_none()
    );
    assert!(terminal_app.hits.rect_of(HitId::ComposerSend).is_none());
    assert_eq!(
        terminal_app
            .hits
            .rect_of(HitId::Pane(Pane::Composer))
            .unwrap()
            .width,
        41
    );
}
