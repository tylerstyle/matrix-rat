//! What is dimmed behind an open window. The terminal dims the cells themselves; the browser is
//! told rectangles to lay a shade over. These do not overlap, and leave out what stays bright: the
//! window, and what can still be used beside it, such as the key bar. In the second test: what lies
//! over the chat and dims nothing (a toast, say). The browser is told where, and cuts it out of the
//! pictures that it draws over the grid.

use super::*;

#[test]
fn browser_backdrop_dim_uses_overlay_rects_without_cell_dim_and_keeps_terminal_dim() {
    use super::hit::HitId;
    use crate::app::UpdateBanner;
    use crate::images::testing::remote_image;
    use crate::modal::Modal;
    use crate::platform::Platform;
    use ratatui::style::Modifier;

    let check_disjoint_and_exact =
        |app: &App, w: u16, h: u16, expected_dim: &dyn Fn(u16, u16) -> bool, ctx: &str| {
            let rects = app.backdrop_dim();
            assert!(!rects.is_empty(), "{ctx}: expected browser backdrop rects");
            for r in rects {
                assert!(r.width > 0 && r.height > 0, "{ctx}: empty rect {r:?}");
            }
            for y in 0..h {
                for x in 0..w {
                    let hits = rects.iter().filter(|r| r.contains(x, y)).count();
                    assert!(
                        hits <= 1,
                        "{ctx}: overlapping backdrop rects at ({x},{y}): {rects:?}"
                    );
                    assert_eq!(
                        hits == 1,
                        expected_dim(x, y),
                        "{ctx}: backdrop coverage mismatch at ({x},{y}): rects={rects:?}"
                    );
                }
            }
        };

    let open_kind = |app: &mut App, kind: &str| match kind {
        "emoji" => app.perform(Action::OpenEmoji),
        "settings" => app.perform(Action::OpenSettings),
        "palette" => app.perform(Action::OpenPalette),
        "help" => app.perform(Action::ToggleHelp),
        _ => unreachable!(),
    };

    for kind in ["emoji", "settings", "palette", "help"] {
        // Browser: zero Modifier::DIM on backdrop cells; backdrop_dim() covers every
        // cell outside the popup rect exactly once; closing clears backdrop_dim().
        let mut browser = App::demo();
        browser.set_platform(Platform::Browser);
        let mut bterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
        bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
        assert!(
            browser.backdrop_dim().is_empty(),
            "{kind}: idle browser frame must have no backdrop dim"
        );

        open_kind(&mut browser, kind);
        bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
        let buf = bterm.backend().buffer();
        for y in 0..40u16 {
            for x in 0..120u16 {
                if browser.hits.at(x, y) == Some(HitId::Backdrop) {
                    assert!(
                        !buf[(x, y)].modifier.contains(Modifier::DIM),
                        "{kind}: browser backdrop cell ({x},{y}) must not carry Modifier::DIM"
                    );
                }
            }
        }
        if kind == "emoji" {
            // On Browser, `#emoji-overlay` is native HTML above `#backdrop`, so the
            // entire grid is dimmed cleanly without carving a TUI cutout rectangle.
            assert_eq!(browser.backdrop_dim().len(), 1);
            check_disjoint_and_exact(&browser, 120, 40, &|_, _| true, kind);
        } else {
            let overlay = browser
                .hits
                .rect_of(HitId::Overlay)
                .expect("popup overlay rect");
            assert!(
                browser.backdrop_dim().len() <= 4,
                "{kind}: desktop popup should need <= 4 strips, got {:?}",
                browser.backdrop_dim()
            );
            check_disjoint_and_exact(
                &browser,
                120,
                40,
                &|x, y| {
                    !(x >= overlay.x
                        && x < overlay.right()
                        && y >= overlay.y
                        && y < overlay.bottom())
                },
                kind,
            );
        }

        // Close popup -> backdrop_dim clears.
        browser.modal = None;
        browser.help_open = false;
        bterm.draw(|f| super::draw(f, &mut browser)).unwrap();
        assert!(
            browser.backdrop_dim().is_empty(),
            "{kind}: closing popup must clear browser backdrop dim"
        );

        // Terminal: backdrop_dim stays empty and background cells still carry Modifier::DIM.
        let mut term_app = App::demo();
        term_app.set_platform(Platform::Terminal);
        open_kind(&mut term_app, kind);
        let mut tterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
        tterm.draw(|f| super::draw(f, &mut term_app)).unwrap();
        assert!(
            term_app.backdrop_dim().is_empty(),
            "{kind}: terminal must never emit browser backdrop rects"
        );
        let tbuf = tterm.backend().buffer();
        let mut backdrop_cells = 0usize;
        for y in 0..40u16 {
            for x in 0..120u16 {
                let wide_follower = x > 0 && crate::text::width(tbuf[(x - 1, y)].symbol()) > 1;
                if term_app.hits.at(x, y) == Some(HitId::Backdrop) && !wide_follower {
                    backdrop_cells += 1;
                    assert!(
                        tbuf[(x, y)].modifier.contains(Modifier::DIM),
                        "{kind}: terminal backdrop cell ({x},{y}) must still carry Modifier::DIM"
                    );
                }
            }
        }
        assert!(
            backdrop_cells > 0,
            "{kind}: expected non-empty terminal backdrop"
        );
    }

    // Non-dimming overlays (Search bar and Context menu) emit no backdrop rects in browser.
    let mut search_app = App::demo();
    search_app.set_platform(Platform::Browser);
    let mut sterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
    sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
    search_app.perform(Action::Search);
    assert!(matches!(search_app.modal, Some(Modal::Search(_))));
    sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
    assert!(
        search_app.backdrop_dim().is_empty(),
        "Search bar must not dim the browser backdrop"
    );
    search_app.modal = None;
    search_app.perform(Action::ContextMenu);
    assert!(matches!(search_app.modal, Some(Modal::Menu(_))));
    sterm.draw(|f| super::draw(f, &mut search_app)).unwrap();
    assert!(
        search_app.backdrop_dim().is_empty(),
        "Context menu must not dim the browser backdrop"
    );

    // Picture viewer + stacked Command palette on desktop: palette cutout stays bright
    // and the viewer frame behind it is dimmed via backdrop_dim().
    let mut viewer_app = App::demo();
    viewer_app.set_platform(Platform::Browser);
    viewer_app
        .images
        .open_viewer(&remote_image("mxc://example.org/pic", Some((64, 64))));
    let mut vterm = Terminal::new(TestBackend::new(120, 40)).unwrap();
    vterm.draw(|f| super::draw(f, &mut viewer_app)).unwrap();
    assert!(
        viewer_app.backdrop_dim().is_empty(),
        "desktop full-screen viewer alone needs no backdrop dim"
    );
    viewer_app.perform(Action::OpenPalette);
    vterm.draw(|f| super::draw(f, &mut viewer_app)).unwrap();
    let pal_rect = viewer_app
        .hits
        .rect_of(HitId::Overlay)
        .expect("palette overlay over viewer");
    check_disjoint_and_exact(
        &viewer_app,
        120,
        40,
        &|x, y| {
            !(x >= pal_rect.x && x < pal_rect.right() && y >= pal_rect.y && y < pal_rect.bottom())
        },
        "palette over viewer",
    );

    // Phone (41x23 with key bar) + picture viewer alone: viewer area and key bar stay
    // uncovered while composer + status below the key bar are dimmed.
    let mut phone_v = App::demo();
    phone_v.set_platform(Platform::Browser);
    phone_v.set_key_bar(true);
    phone_v
        .images
        .open_viewer(&remote_image("mxc://example.org/pic", Some((64, 64))));
    let mut pvterm = Terminal::new(TestBackend::new(41, 23)).unwrap();
    pvterm.draw(|f| super::draw(f, &mut phone_v)).unwrap();
    let esc_r = phone_v
        .hits
        .rect_of(HitId::KeyBar(crate::keybar::BarKey::Esc))
        .expect("phone keybar Esc");
    assert!(
        !phone_v.backdrop_dim().iter().any(|r| r.contains(5, 2)),
        "phone viewer area must stay uncovered"
    );
    assert!(
        !phone_v
            .backdrop_dim()
            .iter()
            .any(|r| r.contains(esc_r.x, esc_r.y)),
        "phone keybar must stay uncovered under viewer"
    );
    assert!(
        phone_v.backdrop_dim().iter().any(|r| r.contains(0, 22)),
        "phone status line below keybar must be dimmed under viewer"
    );

    // Desktop Help + UpdateReload offer: both Help and the bottom status row stay
    // uncovered while the rest of the screen is dimmed.
    let mut upd_app = App::demo();
    upd_app.set_platform(Platform::Browser);
    upd_app.set_update_banner(UpdateBanner::Offer);
    upd_app.perform(Action::ToggleHelp);
    let mut uterm = Terminal::new(TestBackend::new(100, 30)).unwrap();
    uterm.draw(|f| super::draw(f, &mut upd_app)).unwrap();
    let help_rect = upd_app.hits.rect_of(HitId::Overlay).expect("help rect");
    check_disjoint_and_exact(
        &upd_app,
        100,
        30,
        &|x, y| {
            y < 29
                && !(x >= help_rect.x
                    && x < help_rect.right()
                    && y >= help_rect.y
                    && y < help_rect.bottom())
        },
        "help with update reload banner",
    );

    // Stacked Help + modal: Help stays dimmed and ONLY the topmost modal box is cut
    // out with pairwise-disjoint strips (catches missing subtract_backdrop(area)).
    let mut stack_app = App::demo();
    stack_app.set_platform(Platform::Browser);
    let mut st_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    stack_app.perform(Action::ToggleHelp);
    st_term.draw(|f| super::draw(f, &mut stack_app)).unwrap();
    let stacked_help = stack_app.hits.rect_of(HitId::Overlay).expect("help rect");
    stack_app.perform(Action::OpenSettings);
    stack_app.help_open = true;
    assert!(stack_app.help_open && matches!(stack_app.modal, Some(Modal::Settings(_))));
    st_term.draw(|f| super::draw(f, &mut stack_app)).unwrap();
    let modal_rect = stack_app
        .hits
        .last_rect_of(HitId::Overlay)
        .expect("settings modal rect over help");
    assert_ne!(modal_rect, stacked_help);
    check_disjoint_and_exact(
        &stack_app,
        120,
        40,
        &|x, y| {
            !(x >= modal_rect.x
                && x < modal_rect.right()
                && y >= modal_rect.y
                && y < modal_rect.bottom())
        },
        "settings modal stacked over help",
    );
    // Verify at least one cell inside Help (outside Settings) IS dimmed.
    assert!(
        stack_app
            .backdrop_dim()
            .iter()
            .any(|r| r.contains(stacked_help.x, stacked_help.y)),
        "Help box behind Settings modal must be dimmed"
    );

    // Menu drawn over Help: focus the sidebar so the room menu anchors near x=4
    // and protrudes outside Help's centered box, genuinely exercising ui/menu.rs's
    // undim_backdrop call.
    let mut menu_help = App::demo();
    menu_help.set_platform(Platform::Browser);
    menu_help.perform(Action::Focus(crate::action::Pane::Sidebar));
    let mut mh_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
    menu_help.perform(Action::ContextMenu);
    assert!(matches!(menu_help.modal, Some(Modal::Menu(_))));
    menu_help.help_open = true;
    mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
    let mh_menu = menu_help
        .hits
        .last_rect_of(HitId::Overlay)
        .expect("menu rect over help");
    let mh_help_union = menu_help.hits.rect_of(HitId::Overlay).expect("union rect");
    // Draw Help alone at the same size to obtain Help's exact rect.
    menu_help.modal = None;
    mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
    let mh_help = menu_help.hits.rect_of(HitId::Overlay).expect("help rect");
    assert_ne!(mh_menu, mh_help);
    assert_eq!(mh_help_union, mh_help.union(mh_menu));
    let menu_sticks_out = (mh_menu.y..mh_menu.bottom()).any(|y| {
        (mh_menu.x..mh_menu.right()).any(|x| {
            !(x >= mh_help.x && x < mh_help.right() && y >= mh_help.y && y < mh_help.bottom())
        })
    });
    assert!(
        menu_sticks_out,
        "precondition: menu {mh_menu:?} must extend outside Help {mh_help:?} so undim_backdrop is exercised"
    );
    // Re-open sidebar room menu over Help and verify exact disjoint dim excluding
    // both Help and the protruding Menu.
    menu_help.help_open = false;
    menu_help.perform(Action::Focus(crate::action::Pane::Sidebar));
    mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
    menu_help.perform(Action::ContextMenu);
    assert!(matches!(menu_help.modal, Some(Modal::Menu(_))));
    menu_help.help_open = true;
    mh_term.draw(|f| super::draw(f, &mut menu_help)).unwrap();
    let mh_menu = menu_help
        .hits
        .last_rect_of(HitId::Overlay)
        .expect("menu rect over help");
    check_disjoint_and_exact(
        &menu_help,
        120,
        40,
        &|x, y| {
            let in_help =
                x >= mh_help.x && x < mh_help.right() && y >= mh_help.y && y < mh_help.bottom();
            let in_menu =
                x >= mh_menu.x && x < mh_menu.right() && y >= mh_menu.y && y < mh_menu.bottom();
            !(in_help || in_menu)
        },
        "menu over help",
    );

    // video_open() in the browser:
    // (a) desktop: #video-overlay brings its own scrim, so backdrop_dim is empty and
    //     zero cells carry Modifier::DIM;
    // (b) phone with key bar: below-band dimmed with key bar cut out;
    // (c) Help over video: Help dims overlay_area with Help box cut out.
    let make_video_app = |phone: bool| {
        use crate::matrix::{MatrixHandle, SyncStatus};
        use crate::model::{Attachment, ItemRef, MediaKind, Message, Room, RoomKind, SendState};
        use matrix_sdk::ruma::events::room::MediaSource;
        let (handle, _cmds) = MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &crate::config::Config::default(),
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::NothingHere),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        let url = "mxc://example.org/vid1".to_owned();
        let msg = Message {
            id: "vid1".to_owned(),
            item: Some(ItemRef::Event("$vid1".to_owned())),
            sender: "alice".to_owned(),
            time: "10:00".to_owned(),
            day: "Today".to_owned(),
            body: "🎞 clip.mp4".to_owned(),
            state: SendState::Sent,
            file: Some(Attachment {
                key: url.clone(),
                name: "clip.mp4".to_owned(),
                size: Some(1024),
                kind: MediaKind::Video,
                source: Box::new(MediaSource::Plain(url.into())),
                audio: None,
                mime: Some("video/mp4".to_owned()),
                gif_loop: false,
            }),
            ..Message::default()
        };
        let mut room = Room::new("!alpha", "Alpha", RoomKind::Room);
        room.messages.push(msg);
        app.rooms = vec![room];
        app.active = 0;
        app.sync = Some(SyncStatus::Synced);
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(phone);
        app.set_key_bar(phone);
        app.set_video_formats(crate::video::Formats::ALL);
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = Some(0);
        app.perform(Action::Open);
        assert!(
            app.video_open(),
            "video overlay should open (phone={phone})"
        );
        app
    };

    let mut vid_desk = make_video_app(false);
    let mut vd_term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    vd_term.draw(|f| super::draw(f, &mut vid_desk)).unwrap();
    assert!(
        vid_desk.backdrop_dim().is_empty(),
        "desktop browser video overlay alone needs no #backdrop rects"
    );
    let vd_buf = vd_term.backend().buffer();
    for y in 0..40u16 {
        for x in 0..120u16 {
            assert!(
                !vd_buf[(x, y)].modifier.contains(Modifier::DIM),
                "desktop browser video cell ({x},{y}) must not carry Modifier::DIM"
            );
        }
    }
    // Help over desktop browser video: dims everything outside Help's box.
    vid_desk.perform(Action::ToggleHelp);
    vd_term.draw(|f| super::draw(f, &mut vid_desk)).unwrap();
    let vid_help = vid_desk
        .hits
        .rect_of(HitId::Overlay)
        .expect("help rect over video");
    check_disjoint_and_exact(
        &vid_desk,
        120,
        40,
        &|x, y| {
            !(x >= vid_help.x && x < vid_help.right() && y >= vid_help.y && y < vid_help.bottom())
        },
        "help over desktop browser video",
    );

    // Phone with key bar + browser video: overlay_area (above band) and keybar stay
    // uncovered, while the below-band margins, composer, and status line are dimmed.
    let mut vid_phone = make_video_app(true);
    let mut vp_term = Terminal::new(TestBackend::new(41, 23)).unwrap();
    vp_term.draw(|f| super::draw(f, &mut vid_phone)).unwrap();
    let band_top = 23u16 - vid_phone.video_bottom_rows();
    let kb_rect = vid_phone
        .hits
        .last_rect_of(HitId::Overlay)
        .expect("phone keybar overlay rect");
    assert!(
        band_top < 23 && kb_rect.y >= band_top,
        "expected keybar in below band: band_top={band_top}, kb={kb_rect:?}"
    );
    check_disjoint_and_exact(
        &vid_phone,
        41,
        23,
        &|x, y| {
            y >= band_top
                && !(x >= kb_rect.x
                    && x < kb_rect.right()
                    && y >= kb_rect.y
                    && y < kb_rect.bottom())
        },
        "phone browser video below-band with key bar cut out",
    );
}

#[test]
fn browser_overlay_cutouts_are_pairwise_disjoint_and_suppressed_when_background_covered() {
    use crate::action::Action;
    use crate::model::{Message, Room, RoomKind, SendState};
    use crate::platform::Platform;
    use ratatui::layout::Rect;

    // 1. Overlapping cutouts normalize to strictly pairwise-disjoint rectangles.
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let mut room = Room::new("!cutout:example.org", "cutout", RoomKind::Room);
    for i in 0..30 {
        room.messages.push(Message {
            id: format!("m-{i}"),
            state: SendState::Sent,
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: format!("message {i}"),
            ..Message::default()
        });
    }
    app.rooms = vec![room];
    app.active = 0;
    app.timeline.scroll = 5;

    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|frame| {
        super::draw(frame, &mut app);
        assert!(
            !app.overlay_cutouts().is_empty(),
            "scrolled timeline must record corner pill cutout"
        );
        let a = Rect::new(10, 5, 20, 8);
        let b = Rect::new(18, 8, 16, 10);
        super::add_overlay_cutout(frame, &mut app, a);
        super::add_overlay_cutout(frame, &mut app, b);
        super::add_overlay_cutout(frame, &mut app, Rect::new(0, 0, 0, 5));
        super::add_overlay_cutout(frame, &mut app, Rect::new(75, 20, 20, 20));
    })
    .unwrap();

    let cutouts = app.overlay_cutouts();
    assert!(cutouts.len() >= 3);
    for i in 0..cutouts.len() {
        let ri = Rect::new(
            cutouts[i].x,
            cutouts[i].y,
            cutouts[i].width,
            cutouts[i].height,
        );
        assert!(!ri.is_empty());
        assert!(ri.right() <= 80 && ri.bottom() <= 24, "must clamp: {ri:?}");
        for rj_src in &cutouts[i + 1..] {
            let rj = Rect::new(rj_src.x, rj_src.y, rj_src.width, rj_src.height);
            assert!(
                ri.intersection(rj).is_empty(),
                "overlay_cutouts must be strictly disjoint: {ri:?} vs {rj:?}"
            );
        }
    }
    assert!(
        cutouts.iter().any(|c| c.contains(19, 9)),
        "overlap cell must stay covered by exactly one cutout"
    );

    // 2. Dimming modals (Settings, Help) must NOT leak background corner-pill cutouts.
    app.perform(Action::OpenSettings);
    assert!(super::image::background_covered(&app));
    term.draw(|frame| super::draw(frame, &mut app)).unwrap();
    assert!(
        app.overlay_cutouts().is_empty(),
        "Settings must not leak corner pill cutouts: {:?}",
        app.overlay_cutouts()
    );
    app.modal = None;
    app.perform(Action::ToggleHelp);
    assert!(super::image::background_covered(&app));
    term.draw(|frame| super::draw(frame, &mut app)).unwrap();
    assert!(
        app.overlay_cutouts().is_empty(),
        "Help must not leak corner pill cutouts: {:?}",
        app.overlay_cutouts()
    );
}
