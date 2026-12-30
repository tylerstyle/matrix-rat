use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Clear};

use super::{BROWSER_AVATAR_SENTINEL, effective_row_style};
use crate::app::App;
use crate::images::AvatarKind;
use crate::images::testing::remote_image;
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::image::{Avatar, Inline, draw_avatar, draw_inline, verify};

#[test]
fn browser_avatar_clear_uses_effective_background_for_highlighted_reversed_and_underlined_rows() {
    use crate::action::Pane;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    // 1. `themes/terminal.toml`: `room_active` is `{ fg = blue, bold, reversed }` (no bg)
    //    and `room_cursor` is `{ bold, underline }` (no bg).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.theme = Theme::builtin("terminal").expect("terminal theme exists");
    app.room_previews = false;
    app.focus = Pane::Sidebar;

    let active_idx = app.active;
    let other_idx = (active_idx + 1) % app.rooms.len();
    let third_idx = (active_idx + 2) % app.rooms.len();
    let urls = [
        "mxc://example.org/term-active",
        "mxc://example.org/term-cursor",
        "mxc://example.org/term-plain",
    ];
    app.rooms[active_idx].avatar = Some(urls[0].into());
    app.rooms[other_idx].avatar = Some(urls[1].into());
    app.rooms[third_idx].avatar = Some(urls[2].into());
    // Put cursor on `other_idx` so `active_idx` is reversed, `other_idx` is underlined,
    // and `third_idx` is plain.
    app.sidebar.cursor = other_idx;

    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    for url in urls {
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (64, 64),
        });
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let placements = app.avatar_placements().to_vec();
    assert_eq!(placements.len(), 3, "{placements:?}");

    let buf = terminal.backend().buffer();
    // Identify each placed row by its neighbour cell's style.
    let mut saw_reversed_blue = false;
    let mut saw_underlined = false;
    let mut saw_plain = false;
    for p in &placements {
        let neighbour = &buf[(p.x + p.width, p.y)];
        for x in p.x..p.x + p.width {
            let cell = &buf[(x, p.y)];
            assert_eq!(cell.symbol(), " ");
            if neighbour.modifier.contains(Modifier::REVERSED) {
                assert_eq!(
                    cell.bg,
                    Color::Blue,
                    "reversed room_active row must clear to effective bg Blue, not page Reset"
                );
                assert_eq!(cell.modifier, Modifier::empty());
                saw_reversed_blue = true;
            } else if neighbour.modifier.contains(Modifier::UNDERLINED) {
                assert_eq!(cell.bg, Color::Reset);
                assert_eq!(cell.modifier, Modifier::empty());
                saw_underlined = true;
            } else {
                assert_eq!(cell.bg, Color::Reset);
                assert_eq!(cell.modifier, Modifier::empty());
                saw_plain = true;
            }
        }
    }
    assert!(
        saw_reversed_blue && saw_underlined && saw_plain,
        "expected reversed={saw_reversed_blue}, underlined={saw_underlined}, plain={saw_plain}"
    );

    // Also when cursor rests ON the open room (`REVERSED | UNDERLINED`): effective bg is still Blue.
    app.sidebar.cursor = active_idx;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let active_p = app
        .avatar_placements()
        .iter()
        .find(|p| {
            let n = &buf[(p.x + p.width, p.y)];
            n.modifier.contains(Modifier::REVERSED) && n.modifier.contains(Modifier::UNDERLINED)
        })
        .expect("reversed + underlined active room placement");
    for x in active_p.x..active_p.x + active_p.width {
        assert_eq!(buf[(x, active_p.y)].bg, Color::Blue);
        assert_eq!(buf[(x, active_p.y)].modifier, Modifier::empty());
    }

    // 2. Highlighted + underlined rows (`themes/high-contrast.toml`):
    //    `room_active` has `bg = #ffff00`, `room_cursor` has `bg = #3a3a3a, underline`.
    app.theme = Theme::builtin("high-contrast").expect("high-contrast theme exists");
    app.sidebar.cursor = other_idx;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let mut saw_yellow_bg = false;
    let mut saw_cursor_bg = false;
    for p in app.avatar_placements() {
        let neighbour = &buf[(p.x + p.width, p.y)];
        for x in p.x..p.x + p.width {
            let cell = &buf[(x, p.y)];
            assert_eq!(cell.symbol(), " ");
            assert_eq!(cell.modifier, Modifier::empty());
            if neighbour.bg == Color::Rgb(0xff, 0xff, 0x00) {
                assert_eq!(cell.bg, Color::Rgb(0xff, 0xff, 0x00));
                saw_yellow_bg = true;
            } else if neighbour.bg == Color::Rgb(0x3a, 0x3a, 0x3a) {
                assert_eq!(cell.bg, Color::Rgb(0x3a, 0x3a, 0x3a));
                saw_cursor_bg = true;
            }
        }
    }
    assert!(
        saw_yellow_bg && saw_cursor_bg,
        "expected highlighted yellow={saw_yellow_bg} and cursor gray={saw_cursor_bg}"
    );

    // 3. Reversed neighbour cell with `Color::Reset` fg stays `(Reset, Reset, REVERSED)`
    //    even on a theme with coloured `base_fg` (ratzilla draws it reversed directly),
    //    whereas an explicit `surface` style substitutes `base_fg` when non-Reset.
    let terminal_theme = Theme::builtin("terminal").expect("terminal theme exists");
    let dark_theme = Theme::builtin("rat-dark").expect("rat-dark theme exists");
    let dark_base_bg = dark_theme.style(Role::Text).bg.unwrap();
    let dark_base_fg = dark_theme.style(Role::Text).fg.unwrap();
    assert_ne!(dark_base_bg, Color::Reset);
    assert_ne!(dark_base_fg, Color::Reset);

    let mut rev_cell = ratatui::buffer::Cell::default();
    rev_cell.fg = Color::Reset;
    rev_cell.bg = Color::Reset;
    rev_cell.modifier = Modifier::REVERSED;
    assert_eq!(
        effective_row_style(Some(&rev_cell), None, &terminal_theme),
        (Color::Reset, Color::Reset, Modifier::REVERSED)
    );
    assert_eq!(
        effective_row_style(Some(&rev_cell), None, &dark_theme),
        (Color::Reset, Color::Reset, Modifier::REVERSED)
    );
    assert_eq!(
        effective_row_style(
            None,
            Some(Style::default().add_modifier(Modifier::REVERSED)),
            &dark_theme
        ),
        (Color::Reset, dark_base_fg, Modifier::empty())
    );

    // 4. Non-reversed cell with `bg == Color::Reset` resolves to the theme's base bg.
    let mut reset_bg_cell = ratatui::buffer::Cell::default();
    reset_bg_cell.fg = Color::White;
    reset_bg_cell.bg = Color::Reset;
    assert_eq!(
        effective_row_style(Some(&reset_bg_cell), None, &dark_theme),
        (Color::Reset, dark_base_bg, Modifier::empty())
    );
    assert_eq!(
        effective_row_style(None, Some(Style::default().fg(Color::White)), &dark_theme),
        (Color::Reset, dark_base_bg, Modifier::empty())
    );
}

#[test]
fn browser_completion_popup_over_composer_pill_restores_initial_tile() {
    use crate::action::Pane;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{MatrixEvent, OwnProfile};
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.focus = Pane::Composer;
    app.own_profile = Some(OwnProfile {
        display_name: Some("Alice".into()),
        avatar: Some("mxc://example.org/own-pill".into()),
        ..OwnProfile::default()
    });

    // Phone viewport (`44×20`, `< NARROW_WIDTH`, one-pane chat) so the composer's
    // own-profile pill sits on the top border near the right side while a 2-line draft's
    // 24-col room completion popup anchors above line 2 and overlaps exactly one cell
    // of the 2-cell pill.
    const W: u16 = 44;
    const H: u16 = 20;
    app.rooms[0].alias = Some("#gen:x.org".into());
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: "mxc://example.org/own-pill".into(),
        bytes: vec![0x89, b'P', b'N', b'G'],
        mime: "image/png",
        original: (96, 96),
    });

    // Without completion, the composer's own-profile avatar is placed at `(pill_x+1, y)`.
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.avatar_placements().len(), 1);
    let pill_av = app.avatar_placements()[0];

    // Type a 2-line draft whose line 2 triggers room completion partially overlapping
    // the 2-cell own-profile pill (1 cell covered by popup, 1 cell uncovered).
    let send_str = |app: &mut App, s: &str| {
        for ch in s.chars() {
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            )));
        }
    };
    let mut partial_popup = None;
    let mut last_seen = None;
    for pad in 0..24 {
        app.composer.set_text("");
        app.complete.active = None;
        send_str(&mut app, "first line");
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::SHIFT,
        )));
        if pad > 0 {
            for _ in 0..pad {
                app.on_event(InputEvent::Key(KeyEvent::new(
                    KeyCode::Char('a'),
                    KeyModifiers::NONE,
                )));
            }
            send_str(&mut app, " ");
        }
        send_str(&mut app, "#gen");
        assert!(
            app.complete.active.is_some(),
            "expected active room completion popup"
        );
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        // The own-profile pill sits on the composer's top border, one row above
        // `app.composer_view.area` (`text_area`).
        let composer_top = app.composer_view.area.y.saturating_sub(1);
        let bar = crate::ui::rooms_bar::height(&app, true, Rect::new(0, 0, W, H - 1), false, 0);
        let chat_area = Rect::new(0, bar, W, H - 1 - bar);
        let p =
            crate::ui::complete::area(&app, chat_area, Rect::new(0, 0, W, H), composer_top, None);
        last_seen = p;
        if let Some(p) = p
            && p.top() <= composer_top
            && p.bottom() > composer_top
            && ((p.left() <= pill_av.x && p.right() == pill_av.x + 1)
                || (p.left() == pill_av.x + 1 && p.right() > pill_av.x + 1))
        {
            partial_popup = Some(p);
            break;
        }
    }
    let popup_rect = partial_popup.unwrap_or_else(|| {
        panic!("no partial overlap found: pill={pill_av:?}, last_popup={last_seen:?}")
    });
    let composer_y = app.composer_view.area.y.saturating_sub(1);
    let expected_tile_x = pill_av.x;

    // The half-covered composer pill avatar stays mounted while the completion popup
    // is recorded as a cutout so CSS `clip-path` covers only the overlapped cell.
    let cutouts = app.overlay_cutouts();
    assert!(
        cutouts
            .iter()
            .any(|c| c.contains(popup_rect.x, popup_rect.y)),
        "completion popup {popup_rect:?} must be recorded in overlay_cutouts: {cutouts:?}"
    );
    assert!(
        app.avatar_placements()
            .iter()
            .any(|p| p.y == composer_y && p.x == expected_tile_x),
        "half-covered composer pill avatar must stay mounted with cutout: {:?}",
        app.avatar_placements()
    );
    let uncovered_x = if popup_rect.right() == expected_tile_x + 1 {
        expected_tile_x + 1
    } else {
        expected_tile_x
    };
    let buf = terminal.backend().buffer();
    let uncovered = &buf[(uncovered_x, composer_y)];
    assert_eq!(
        uncovered.underline_color, BROWSER_AVATAR_SENTINEL,
        "uncovered tile cell ({uncovered_x}, {composer_y}) must stay cleared for clipped avatar, got {uncovered:?}"
    );
}

#[test]
fn browser_verify_drops_placement_overwritten_after_draw() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let url_a = "mxc://example.org/verify-a";
    let url_b = "mxc://example.org/verify-b";
    let theme = app.theme.clone();

    let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    // Queue and load both avatars.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url_a,
                Avatar::user(Rect::new(2, 2, 2, 1)),
                false,
            );
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url_b,
                Avatar::user(Rect::new(2, 4, 2, 1)),
                false,
            );
        })
        .unwrap();
    for url in [url_a, url_b] {
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (64, 64),
        });
    }

    // Draw both placements over coloured initial tiles, then simulate an unregistered
    // overlay overwriting only (3, 2) of `url_a`. `verify` must drop `url_a`, restore its
    // untouched cell (2, 2) back to the initial tile (never blank), and leave the
    // overwritten cell (3, 2) intact.
    let tile_bg = Color::Rgb(180, 60, 90);
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let area = frame.area();
            frame.buffer_mut().set_style(area, theme.style(Role::Text));
            for &(x, sym) in &[(2u16, "A"), (3u16, "B")] {
                let c = &mut frame.buffer_mut()[(x, 2)];
                c.set_symbol(sym);
                c.bg = tile_bg;
                c.modifier = Modifier::BOLD;
            }
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url_a,
                Avatar::user(Rect::new(2, 2, 2, 1)),
                false,
            );
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url_b,
                Avatar::user(Rect::new(2, 4, 2, 1)),
                false,
            );
            // Future overlay outside `app.modal` paints over (3, 2).
            frame.buffer_mut()[(3, 2)].set_symbol("│");
            verify(frame, &mut app);
        })
        .unwrap();

    assert_eq!(app.avatar_placements().len(), 1);
    assert_eq!(app.avatar_placements()[0].rect(), Rect::new(2, 4, 2, 1));
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(2, 2)].symbol(), "A");
    assert_eq!(buf[(2, 2)].bg, tile_bg);
    assert!(buf[(2, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(3, 2)].symbol(), "│");
}

#[test]
fn browser_verify_cutout_restores_only_still_cleared_cells() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let url = "mxc://example.org/occlude-partial";
    let theme = app.theme.clone();
    let tile_bg = Color::Rgb(40, 140, 180);

    let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::user(Rect::new(4, 2, 2, 1)),
                false,
            );
        })
        .unwrap();
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: url.into(),
        bytes: vec![0x89, b'P', b'N', b'G'],
        mime: "image/png",
        original: (64, 64),
    });

    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let area = frame.area();
            frame.buffer_mut().set_style(area, theme.style(Role::Text));
            for &(x, sym) in &[(4u16, "C"), (5u16, "D")] {
                let c = &mut frame.buffer_mut()[(x, 2)];
                c.set_symbol(sym);
                c.bg = tile_bg;
                c.modifier = Modifier::BOLD;
            }
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::user(Rect::new(4, 2, 2, 1)),
                false,
            );
            // Another widget already painted (5, 2) before verify runs.
            app.overlay_cutouts.clear();
            frame.buffer_mut()[(5, 2)].set_symbol("X");
            crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 2, 1));
            verify(frame, &mut app);
        })
        .unwrap();

    assert!(app.avatar_placements().is_empty());
    let buf = terminal.backend().buffer();
    // Untouched cleared cell (4, 2) restores its saved initial tile.
    assert_eq!(buf[(4, 2)].symbol(), "C");
    assert_eq!(buf[(4, 2)].bg, tile_bg);
    // Already-overwritten cell (5, 2) is NOT clobbered.
    assert_eq!(buf[(5, 2)].symbol(), "X");
}

#[test]
fn browser_verify_does_not_restore_cells_cleared_by_reset_popup_on_terminal_theme() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let theme = Theme::builtin("terminal").expect("terminal theme exists");
    assert_eq!(
        theme.style(Role::Text).bg.unwrap_or(Color::Reset),
        Color::Reset
    );
    let url = "mxc://example.org/terminal-popup";
    let tile_bg = Color::Cyan;

    let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::whole(Rect::new(2, 2, 4, 2), AvatarKind::Room),
                false,
            );
        })
        .unwrap();
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: url.into(),
        bytes: vec![0x89, b'P', b'N', b'G'],
        mime: "image/png",
        original: (64, 64),
    });

    terminal
        .draw(|frame| {
            app.images.begin_frame();
            // Plain `terminal` row: Reset fg/bg, empty modifiers.
            let area = frame.area();
            frame.buffer_mut().set_style(area, Style::default());
            for y in 2..4 {
                for x in 2..6 {
                    let c = &mut frame.buffer_mut()[(x, y)];
                    c.set_symbol(if x == 2 && y == 2 { "A" } else { " " });
                    c.bg = tile_bg;
                    c.modifier = Modifier::BOLD;
                }
            }
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::whole(Rect::new(2, 2, 4, 2), AvatarKind::Room),
                false,
            );
            // Cleared cells carry the sentinel underline_color on browser path.
            assert_eq!(
                frame.buffer_mut()[(2, 2)].underline_color,
                BROWSER_AVATAR_SENTINEL
            );
            // Half-cover the 4×2 avatar with a `Clear` + Reset-styled bordered popup
            // at x=4..14, y=1..5: (4, 2) gets `│`, (5, 2) gets `(" ", Reset, Reset, empty)`
            // with `underline_color == Color::Reset`.
            let popup = Rect::new(4, 1, 10, 4);
            frame.render_widget(Clear, popup);
            frame.render_widget(Block::bordered().style(Style::default()), popup);
            verify(frame, &mut app);
        })
        .unwrap();

    assert!(app.avatar_placements().is_empty());
    let buf = terminal.backend().buffer();
    // Uncovered left half (cols 2..4, rows 2..4) is restored to its initial tile.
    assert_eq!(buf[(2, 2)].symbol(), "A");
    assert_eq!(buf[(2, 2)].bg, tile_bg);
    assert!(buf[(2, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(2, 2)].underline_color, Color::Reset);
    assert_eq!(buf[(3, 2)].bg, tile_bg);
    assert_eq!(buf[(2, 3)].bg, tile_bg);
    assert_eq!(buf[(3, 3)].bg, tile_bg);
    // Popup border (col 4) and Reset-styled interior (col 5) are NOT restored.
    assert_eq!(buf[(4, 2)].symbol(), "│");
    assert_eq!(buf[(5, 2)].symbol(), " ");
    assert_eq!(buf[(5, 2)].bg, Color::Reset);
    assert!(!buf[(5, 2)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(5, 3)].symbol(), " ");
    assert_eq!(buf[(5, 3)].bg, Color::Reset);
    assert!(!buf[(5, 3)].modifier.contains(Modifier::BOLD));
}

#[test]
fn browser_real_pictures_clear_cells_occlude_verify_and_fall_back() {
    use crate::images::PictureKind;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    let mut info = remote_image("mxc://example.org/video-thumb", Some((360, 180)));
    info.name = "clip.mp4".to_owned();

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    // 1. First draw queues the fetch; placeholder shows while loading.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: true,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
        })
        .unwrap();
    assert!(app.picture_placements().is_empty());
    let _ = app.images.take_requests();

    // Deliver compressed bytes -> DecodeImage -> decoded bitmap (no SampleBitmapRgba).
    app.on_matrix(MatrixEvent::ImageBytes {
        key: info.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/png",
        original: (360, 180),
        target: (360, 180),
        moves: false,
        from_full: false,
    });
    let os_reqs = app.take_os_requests();
    let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
        panic!("expected DecodeImage");
    };
    let id = *id;
    app.on_browser_image_decoded(id, Ok((360, 180)));
    assert!(app.take_os_requests().is_empty());

    // 2. Second draw places PicturePlacement with play_mark, clears cells to sentinel
    // matching the row's selected background, and does NOT draw text " ▶ " in grid cells.
    let selected_bg = app
        .theme
        .style(Role::MessageSelected)
        .bg
        .unwrap_or(Color::Reset);
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let area = frame.area();
            frame
                .buffer_mut()
                .set_style(area, app.theme.style(Role::Text));
            for y in 2..8 {
                let row = Rect::new(0, y, 80, 1);
                frame
                    .buffer_mut()
                    .set_style(row, app.theme.style(Role::MessageSelected));
            }
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: true,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
            verify(frame, &mut app);
        })
        .unwrap();
    assert_eq!(app.picture_placements().len(), 1);
    let p = app.picture_placements()[0];
    assert_eq!(p.id, id);
    assert_eq!((p.x, p.y, p.width, p.height), (4, 2, 20, 6));
    assert_eq!(p.kind, PictureKind::Inline { play_mark: true });
    let buf = terminal.backend().buffer();
    for y in 2..8 {
        for x in 4..24 {
            assert_eq!(buf[(x, y)].symbol(), " ");
            assert_eq!(buf[(x, y)].bg, selected_bg);
            assert_eq!(buf[(x, y)].underline_color, BROWSER_AVATAR_SENTINEL);
        }
    }

    // 3. Later draw overwriting one cell (e.g. a toast or pill) causes `verify` to drop
    // the placement and restore untouched cells to the placeholder while keeping the overlay.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: true,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
            frame.buffer_mut()[(20, 7)].set_symbol("↓");
            verify(frame, &mut app);
        })
        .unwrap();
    assert!(app.picture_placements().is_empty());
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(4, 2)].symbol(), "╭");
    assert_eq!(buf[(20, 7)].symbol(), "↓");

    // 4. Partial cutout keeps placement mounted; full cutout drops it and restores sentinel cells.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            app.overlay_cutouts.clear();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
            crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(10, 4, 15, 5));
            verify(frame, &mut app);
        })
        .unwrap();
    assert_eq!(app.picture_placements().len(), 1);
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            app.overlay_cutouts.clear();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
            crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 20, 6));
            verify(frame, &mut app);
        })
        .unwrap();
    assert!(app.picture_placements().is_empty());
    assert_eq!(terminal.backend().buffer()[(4, 2)].symbol(), "╭");

    // 5. Canvas failure triggers SampleBitmapRgba half-block fallback on demand.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: true,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
        })
        .unwrap();
    app.report_picture_canvas_failed(id);
    assert!(app.picture_placements().is_empty());
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            let inline = Inline {
                info: &info,
                area: Rect::new(4, 2, 40, 6),
                skip: 0,
                size: (20, 6),
                play_mark: true,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &app.theme, inline);
        })
        .unwrap();
    assert!(matches!(
        app.take_os_requests().as_slice(),
        [crate::app::OsRequest::SampleBitmapRgba { id: sid, .. }] if *sid == id
    ));
}

#[test]
fn browser_verify_drops_fully_cut_and_outside_overwritten_placements() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let url = "mxc://example.org/fully-cut-av";
    let tile_bg = Color::Magenta;
    let mut terminal = Terminal::new(TestBackend::new(30, 12)).unwrap();

    terminal
        .draw(|frame| {
            app.images.begin_frame();
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::user(Rect::new(4, 2, 2, 1)),
                false,
            );
        })
        .unwrap();
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: url.into(),
        bytes: vec![0x89, b'P', b'N', b'G'],
        mime: "image/png",
        original: (64, 64),
    });

    // 1. 100% covered by a cutout -> dropped, still-intact sentinel cells restored.
    terminal
        .draw(|frame| {
            app.images.begin_frame();
            app.overlay_cutouts.clear();
            for &(x, sym) in &[(4u16, "A"), (5u16, "B")] {
                let c = &mut frame.buffer_mut()[(x, 2)];
                c.set_symbol(sym);
                c.bg = tile_bg;
                c.modifier = Modifier::BOLD;
            }
            draw_avatar(
                frame,
                &mut app.images,
                &theme,
                url,
                Avatar::user(Rect::new(4, 2, 2, 1)),
                false,
            );
            crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(4, 2, 2, 1));
            verify(frame, &mut app);
        })
        .unwrap();
    assert!(app.avatar_placements().is_empty());
    assert_eq!(terminal.backend().buffer()[(4, 2)].symbol(), "A");
    assert_eq!(terminal.backend().buffer()[(5, 2)].symbol(), "B");

    // 2. Partially covered by cutout, BUT an uncovered cell is overwritten -> dropped and
    // still-intact uncovered cell restored without clobbering the overwrite.
    let info = remote_image("mxc://example.org/outside-overwrite", Some((360, 120)));
    app.images.request(&info);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: info.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/png",
        original: (360, 120),
        target: (360, 120),
        moves: false,
        from_full: false,
    });
    let [crate::app::OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    app.on_browser_image_decoded(id, Ok((360, 120)));

    terminal
        .draw(|frame| {
            app.images.begin_frame();
            app.overlay_cutouts.clear();
            let inline = Inline {
                info: &info,
                area: Rect::new(2, 2, 12, 4),
                skip: 0,
                size: (12, 4),
                play_mark: false,
                covered: false,
                gif_loop: false,
            };
            draw_inline(frame, &mut app.images, &theme, inline);
            // Cut out right half legitimately; overwrite cell (2, 2) outside cutout.
            crate::ui::add_overlay_cutout(frame, &mut app, Rect::new(8, 2, 6, 4));
            frame.buffer_mut()[(2, 2)].set_symbol("!");
            verify(frame, &mut app);
        })
        .unwrap();
    assert!(app.picture_placements().is_empty());
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(2, 2)].symbol(), "!");
    assert_eq!(buf[(3, 2)].symbol(), "─");
}
