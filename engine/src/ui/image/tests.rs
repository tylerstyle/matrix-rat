use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::background_covered;
use super::cleared::BROWSER_AVATAR_SENTINEL;
use super::inline::{Inline, draw_inline};
use crate::app::App;
use crate::images::ImageStore;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::theme::{DEFAULT_THEME, Theme};

#[test]
fn browser_draw_places_room_user_composer_modal_avatars_and_hides_under_overlays() {
    use crate::action::Action;
    use crate::images::AvatarKind;
    use crate::matrix::{MatrixEvent, OwnProfile};
    use crate::model::RoomKind;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);

    const ROOM_URL: &str = "mxc://example.org/group-room";
    const USER_URL: &str = "mxc://example.org/dm-person";
    const OWN_URL: &str = "mxc://example.org/own-avatar";

    // Assign avatars to a group room, a direct chat (Person), and own profile.
    let room_idx = app
        .rooms
        .iter()
        .position(|r| !r.direct && r.kind != RoomKind::Person)
        .expect("demo has a group room");
    let dm_idx = app
        .rooms
        .iter()
        .position(|r| r.direct || r.kind == RoomKind::Person)
        .expect("demo has a direct chat");
    app.rooms[room_idx].avatar = Some(ROOM_URL.into());
    app.rooms[dm_idx].avatar = Some(USER_URL.into());
    app.own_profile = Some(OwnProfile {
        display_name: Some("Alice".into()),
        avatar: Some(OWN_URL.into()),
        ..OwnProfile::default()
    });

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    // First draw queues avatar downloads; initial tiles remain intact in the grid.
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.avatar_placements().is_empty());
    let queued = app.images.take_avatar_requests();
    assert!(queued.contains(&ROOM_URL.to_owned()), "{queued:?}");
    assert!(queued.contains(&USER_URL.to_owned()), "{queued:?}");
    assert!(queued.contains(&OWN_URL.to_owned()), "{queued:?}");

    // Deliver header-verified browser avatars through the normal MatrixEvent path.
    for url in [ROOM_URL, USER_URL, OWN_URL] {
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.into(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (96, 96),
        });
    }

    // Second draw places all three avatars with the right shapes and clears their tiles.
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let placements = app.avatar_placements().to_vec();
    assert_eq!(placements.len(), 3, "{placements:?}");
    let room_p = placements
        .iter()
        .find(|p| p.kind == AvatarKind::Room)
        .expect("group room placement");
    assert_eq!((room_p.width, room_p.height), (2, 1));
    assert_eq!(
        placements
            .iter()
            .filter(|p| p.kind == AvatarKind::User)
            .count(),
        2
    );
    // Placed tile cells are cleared to spaces so rounded corners do not show the bold
    // initial underneath.
    let buf = terminal.backend().buffer();
    for p in &placements {
        for x in p.x..p.x + p.width {
            assert_eq!(buf[(x, p.y)].symbol(), " ");
        }
    }

    // Help hides every background placement.
    app.perform(Action::ToggleHelp);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.avatar_placements().is_empty());
    app.perform(Action::ToggleHelp);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.avatar_placements().len(), 3);

    // Picture viewer hides every background placement and restores them when closed.
    app.images.open_viewer(&remote_image(
        "mxc://example.org/viewer-pic",
        Some((64, 64)),
    ));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.avatar_placements().is_empty());
    app.images.close_viewer();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.avatar_placements().len(), 3);

    // Settings modal hides every background placement.
    app.perform(Action::OpenSettings);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.avatar_placements().is_empty());
    app.modal = None;

    // OwnProfile modal hides background placements but places its OWN user avatar.
    app.perform(Action::Setting(crate::modal::Setting::Profile));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let modal_placements = app.avatar_placements().to_vec();
    assert_eq!(modal_placements.len(), 1, "{modal_placements:?}");
    assert_eq!(modal_placements[0].kind, AvatarKind::User);
    app.modal = None;

    // With room previews on, sidebar avatars span 4×2 cells.
    app.room_previews = true;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let preview_room = app
        .avatar_placements()
        .iter()
        .find(|p| p.kind == AvatarKind::Room)
        .expect("room preview placement");
    assert_eq!((preview_room.width, preview_room.height), (4, 2));
    assert_eq!(preview_room.total_rows, 2);
    assert_eq!(preview_room.skip, 0);
}

#[test]
fn browser_message_menu_hides_only_the_pictures_under_it() {
    use crate::action::Action;
    use crate::images::AvatarPlacement;
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::MatrixEvent;
    use crate::modal::Modal;
    use crate::platform::Platform;

    // Every room in the list has a picture.
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    let urls: Vec<String> = (0..app.rooms.len())
        .map(|n| format!("mxc://example.org/room-{n}"))
        .collect();
    for (room, url) in app.rooms.iter_mut().zip(&urls) {
        room.avatar = Some(url.clone());
    }
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut draw = |app: &mut App| {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    };
    draw(&mut app);
    for url in &urls {
        app.on_matrix(MatrixEvent::AvatarBytes {
            url: url.clone(),
            bytes: vec![0x89, b'P', b'N', b'G'],
            mime: "image/png",
            original: (96, 96),
        });
    }
    draw(&mut app);
    let before = app.avatar_placements().to_vec();
    assert!(before.len() >= 4, "{before:?}");
    let cells = |p: &AvatarPlacement| Rect::new(p.x, p.y, p.width, p.height);

    // A right click (a long press on a phone) on the top room's picture: its menu
    // opens below, over the pictures of the rooms under it.
    let top = before.iter().min_by_key(|p| (p.y, p.x)).copied().unwrap();
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: top.x,
        row: top.y,
        modifiers: KeyModifiers::NONE,
    }));
    let buffer = draw(&mut app);
    let Some(Modal::Menu(menu)) = &app.modal else {
        panic!("no menu: {:?}", app.modal);
    };
    let (rect, _) = menu.place(app.screen).unwrap();
    assert!(
        before.iter().any(|p| cells(p).intersects(rect)),
        "the menu {rect:?} covers no picture: {before:?}"
    );
    // Partially covered avatars stay mounted and rely on the menu cutout; any avatar
    // 100% covered by the menu is dropped; untouched avatars stay as they were.
    let cutouts = app.overlay_cutouts();
    assert!(
        cutouts.iter().any(|c| c.contains(rect.x, rect.y)),
        "menu rect {rect:?} must be recorded in overlay_cutouts: {cutouts:?}"
    );
    let after = app.avatar_placements().to_vec();
    let mut saw_clipped = false;
    let mut saw_dropped = false;
    for p in &before {
        let fully_cut = cells(p)
            .positions()
            .all(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)));
        let intersects = cells(p).intersects(rect);
        let kept = after.iter().any(|q| cells(q) == cells(p) && q.id == p.id);
        if fully_cut {
            assert!(!kept, "100%-covered avatar {p:?} must be dropped");
            saw_dropped = true;
        } else {
            assert!(
                kept,
                "uncovered or partially covered avatar {p:?} must stay placed: {after:?}"
            );
            if intersects {
                saw_clipped = true;
            }
        }
    }
    assert!(
        saw_clipped || saw_dropped,
        "expected menu {rect:?} to overlap at least one avatar: {before:?}"
    );
    assert_eq!(buffer[(rect.x, rect.y)].symbol(), "╭");
    assert!(!background_covered(&app));
    // In the terminal the menu keeps them all back, as every popup does: a picture
    // sent where something is drawn over it never arrives. (Only that is asked here: a
    // store that is told of it forgets the pictures of the page.)
    app.platform = Platform::Terminal;
    assert!(background_covered(&app));
    app.platform = Platform::Browser;

    // Closed, cutouts clear and every picture is back.
    app.modal = None;
    draw(&mut app);
    assert!(app.overlay_cutouts().is_empty());
    assert_eq!(app.avatar_placements().len(), before.len());

    // The emoji picker is an element of the page over the pictures: they stay, dimmed
    // with everything else and standing still. In the terminal it is drawn over them.
    app.modal = Some(Modal::Emoji(crate::modal::EmojiPicker::default()));
    assert!(!background_covered(&app));
    draw(&mut app);
    assert_eq!(app.avatar_placements().len(), before.len());
    assert!(!app.pictures_may_move());
    app.platform = Platform::Terminal;
    assert!(background_covered(&app));
    app.platform = Platform::Browser;

    // A popup that dims what lies behind it still hides them all and adds no cutouts.
    app.modal = None;
    app.perform(Action::OpenSettings);
    assert!(background_covered(&app));
    draw(&mut app);
    assert!(app.avatar_placements().is_empty());
    assert!(app.overlay_cutouts().is_empty());
}

#[test]
fn browser_message_menu_hides_only_the_timeline_pictures_under_it_play_mark_and_all() {
    use matrix_sdk::ruma::events::room::MediaSource;
    use matrix_sdk::ruma::mxc_uri;

    use crate::app::OsRequest;
    use crate::images::{PictureKind, PicturePlacement};
    use crate::input::{InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::MatrixEvent;
    use crate::modal::Modal;
    use crate::model::{Attachment, MediaKind, Message, Room, RoomKind, SendState};
    use crate::platform::Platform;

    // A picture, a video with its thumbnail and another picture, then some talk.
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 1.0, (900.0, 720.0));
    let pictures = [
        remote_image("mxc://example.org/menu-above", Some((216, 54))),
        remote_image("mxc://example.org/menu-thumb", Some((216, 72))),
        remote_image("mxc://example.org/menu-below", Some((216, 54))),
    ];
    let mut room = Room::new("!menu:example.org", "menu", RoomKind::Room);
    for i in 0..10 {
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
    for (message, info) in room.messages[1..].iter_mut().zip(&pictures) {
        message.image = Some(info.clone());
    }
    room.messages[2].body = "🎞  clip.mp4 · 1:05 · 4 MB".to_owned();
    room.messages[2].file = Some(Attachment {
        key: "mxc://example.org/menu-video".into(),
        name: "clip.mp4".into(),
        size: Some(4_000_000),
        kind: MediaKind::Video,
        source: Box::new(MediaSource::Plain(
            mxc_uri!("mxc://example.org/menu-video").to_owned(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    app.rooms = vec![room];
    app.active = 0;

    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    let mut draw = |app: &mut App| {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    };
    draw(&mut app);
    let _ = app.images.take_requests();
    for info in &pictures {
        let size = info.dimensions.unwrap();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: size,
            target: size,
            moves: false,
            from_full: false,
        });
        let requests = app.take_os_requests();
        let [OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
            panic!("expected DecodeImage: {requests:?}");
        };
        app.on_browser_image_decoded(*id, Ok(size));
    }
    draw(&mut app);
    let before = app.picture_placements().to_vec();
    assert_eq!(before.len(), 3, "{before:?}");
    let mut from_the_top = before.clone();
    from_the_top.sort_by_key(|p| p.y);
    let [above, video, below]: [PicturePlacement; 3] = from_the_top.try_into().unwrap();
    assert_eq!(video.kind, PictureKind::Inline { play_mark: true });

    // A right click (a long press on a phone) on the video's top row, well inside
    // it: the menu opens below, over the rest of the video and the picture after it.
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: video.x + 8,
        row: video.y,
        modifiers: KeyModifiers::NONE,
    }));
    let buffer = draw(&mut app);
    let Some(Modal::Menu(menu)) = &app.modal else {
        panic!("no menu: {:?}", app.modal);
    };
    let (rect, _) = menu.place(app.screen).unwrap();
    let pill = menu
        .quick_react
        .as_ref()
        .and_then(|slots| {
            crate::menu::Menu::place_quick_react(app.screen, slots.len(), menu.anchor, Some(rect))
        })
        .expect("Quick-React Pill fits above menu");
    assert!(video.rect().intersects(rect), "{rect:?} {video:?}");
    assert!(below.rect().intersects(rect), "{rect:?} {below:?}");
    assert!(above.rect().intersects(pill), "{pill:?} {above:?}");
    // On the browser, the floating Quick-React Pill renders as a native HTML toolbar
    // (`#quick-react-pill` at z-index: 5 above `#avatars`, needing no rectangular
    // cutout that would notch its rounded corners). The TUI context menu IS recorded
    // as a disjoint cutout; any picture with >= 1 uncovered cell stays mounted
    // (clipped by `#avatars`), while any 100%-covered picture is dropped.
    let qr = app
        .browser_quick_react()
        .expect("browser quick-react pill snapshot");
    assert!(!qr.standalone);
    assert_eq!(qr.rect, (pill.x, pill.y, pill.width, pill.height));
    assert!(menu.quick_react_shown);
    let cutouts = app.overlay_cutouts();
    assert!(!cutouts.is_empty(), "expected menu cutout: {cutouts:?}");
    for i in 0..cutouts.len() {
        let ri = Rect::new(
            cutouts[i].x,
            cutouts[i].y,
            cutouts[i].width,
            cutouts[i].height,
        );
        for c in &cutouts[i + 1..] {
            let rj = Rect::new(c.x, c.y, c.width, c.height);
            assert!(
                ri.intersection(rj).is_empty(),
                "cutouts must be disjoint: {ri:?} vs {rj:?}"
            );
        }
    }
    assert!(cutouts.iter().any(|c| c.contains(rect.x, rect.y)));
    assert!(!cutouts.iter().any(|c| c.contains(pill.x, pill.y)));
    let after = app.picture_placements().to_vec();
    for p in &before {
        let fully_cut = p
            .rect()
            .positions()
            .all(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)));
        let kept = after.iter().any(|q| q.id == p.id && q.rect() == p.rect());
        assert_eq!(
            kept, !fully_cut,
            "picture {p:?} fully_cut={fully_cut} kept={kept} cutouts={cutouts:?}"
        );
    }
    assert!(
        rect.x > video.x + 3 && after.iter().any(|q| q.id == video.id),
        "partially covered video must stay mounted: {after:?} {rect:?} {video:?}"
    );
    assert_eq!(buffer[(rect.x, rect.y)].symbol(), "╭");
    // Uncovered cells on the video's left stay cleared for the canvas overlay.
    assert_eq!(buffer[(video.x, video.y)].symbol(), " ");
    assert_eq!(
        buffer[(video.x, video.y)].underline_color,
        BROWSER_AVATAR_SENTINEL
    );

    // Closed, cutouts clear and every picture is back.
    app.modal = None;
    draw(&mut app);
    assert!(app.overlay_cutouts().is_empty());
    assert_eq!(app.picture_placements(), before.as_slice());
}

#[test]
fn browser_timeline_corner_pill_overlapping_bottom_right_suppresses_picture_canvas() {
    use crate::matrix::MatrixEvent;
    use crate::model::{Message, Room, RoomKind, SendState};
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 1.0, (900.0, 500.0));
    let info = remote_image("mxc://example.org/pill-cover", Some((450, 200)));
    let mut room = Room::new("!pill:example.org", "pill", RoomKind::Room);
    for i in 0..30 {
        let mut msg = Message {
            id: format!("m-{i}"),
            state: SendState::Sent,
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: format!("message {i}"),
            ..Message::default()
        };
        if i == 15 {
            msg.image = Some(info.clone());
        }
        room.messages.push(msg);
    }
    app.rooms = vec![room];
    app.active = 0;

    let mut terminal = Terminal::new(TestBackend::new(70, 20)).unwrap();
    // Scroll so picture message sits near bottom of timeline; corner_pills will show " ↓ newest ".
    app.timeline.scroll = 10;
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: info.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/png",
        original: (450, 200),
        target: (450, 200),
        moves: false,
        from_full: false,
    });
    let os_reqs = app.take_os_requests();
    let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
        panic!("expected DecodeImage");
    };
    let id = *id;
    app.on_browser_image_decoded(id, Ok((450, 200)));
    assert!(app.take_os_requests().is_empty());

    // Adjust scroll: when the picture sits above the bottom row, it places cleanly; when
    // its bottom-right corner intersects " ↓ newest ", the corner pill is recorded as an
    // overlay cutout and the picture stays mounted without requesting RGBA.
    let mut saw_placed = false;
    let mut clipped_by_pill = false;
    let mut seen = Vec::new();
    for s in 1..30 {
        app.timeline.scroll = s;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..20)
            .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let has_pill = text.contains("↓ newest");
        let placements = app.picture_placements().to_vec();
        let cutouts = app.overlay_cutouts().to_vec();
        if !placements.is_empty() {
            saw_placed = true;
        }
        if has_pill && (!placements.is_empty() || text.contains("cat.png")) {
            seen.push((s, placements.clone(), cutouts.clone()));
        }
        if saw_placed
            && has_pill
            && let Some(pic) = placements.first()
            && pic
                .rect()
                .positions()
                .any(|pos| cutouts.iter().any(|c| c.contains(pos.x, pos.y)))
        {
            assert!(
                pic.rect()
                    .positions()
                    .any(|pos| !cutouts.iter().any(|c| c.contains(pos.x, pos.y))),
                "picture must only be partially covered by corner pill"
            );
            clipped_by_pill = true;
            break;
        }
    }
    assert!(saw_placed, "picture should place when clear of corner pill");
    assert!(
        clipped_by_pill,
        "picture overlapping corner pill at bottom-right must stay mounted with cutout and without RGBA; seen={seen:?}"
    );
    assert!(app.take_os_requests().is_empty());
}

#[test]
fn kitty_dim_backdrop_preserves_placeholders_and_edge_overlays_hold_untransmitted() {
    use crate::action::Action;
    use crate::model::{Message, Room, RoomKind, SendState};
    use crate::platform::Platform;

    // 1. Already-transmitted Kitty image under a dimming popup keeps U+10EEEE and fg id.
    let mut app = App::demo();
    app.set_platform(Platform::Terminal);
    app.images = ImageStore::new(kitty());
    let info = remote_image("mxc://example.org/kitty-audit", Some((450, 160)));
    let mut room = Room::new("!kitty:example.org", "kitty", RoomKind::Room);
    for i in 0..50 {
        room.messages.push(Message {
            id: format!("k-{i}"),
            state: SendState::Sent,
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: format!("line {i}"),
            ..Message::default()
        });
    }
    room.messages[20].image = Some(info.clone());
    app.rooms = vec![room];
    app.active = 0;

    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let _ = app.images.take_requests();
    app.images
        .on_loaded(&info.key, false, Ok(decoded(450, 160)));
    // Place the picture near the top rows (clear of centered Command Palette) and check it transmits.
    let mut transmitted_at = None;
    for s in 0..40 {
        app.timeline.scroll = s;
        app.images.forget_encoded();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal.backend().buffer();
        if let Some(pos) = (0..10)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .find(|&(x, y)| buf[(x, y)].symbol().starts_with('\x1b'))
        {
            transmitted_at = Some((s, pos));
            break;
        }
    }
    let (pic_scroll, _) = transmitted_at.expect("Kitty picture must transmit when uncovered");
    app.timeline.scroll = pic_scroll;
    // Now open Command Palette (dimming popup): U+10EEEE placeholders stay with intact fg RGB id
    // even on dimmed backdrop cells.
    app.perform(Action::OpenPalette);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let buf = terminal.backend().buffer();
    let dimmed_placeholders = (0..40)
        .flat_map(|y| (0..120).map(move |x| &buf[(x, y)]))
        .filter(|c| c.symbol().contains('\u{10eeee}') && c.modifier.contains(Modifier::DIM))
        .collect::<Vec<_>>();
    assert!(
        !dimmed_placeholders.is_empty(),
        "already-transmitted Kitty placeholders must remain visible behind dimming backdrop"
    );
    for cell in dimmed_placeholders {
        assert!(
            matches!(cell.fg, Color::Rgb(..)),
            "Modifier::DIM must preserve Kitty RGB image-id fg color, got {:?}",
            cell.fg
        );
    }

    // 2. Untransmitted Kitty image touched only on its bottom-right edge by a corner pill
    // holds back transmission completely (zero APC sequences). Use a 70-col terminal so the
    // 40-col-capped image (x=27..67) overlaps " ↓ newest " (x=57..67) while its top-left stays clear.
    app.modal = None;
    let mut terminal_narrow = Terminal::new(TestBackend::new(70, 24)).unwrap();
    app.images.forget_encoded();
    let mut held_by_pill = false;
    for s in 1..45 {
        app.timeline.scroll = s;
        app.images.forget_encoded();
        terminal_narrow
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buf = terminal_narrow.backend().buffer();
        let has_pill = (0..24)
            .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .any(|row| row.contains("↓ newest"));
        let has_apc = buf.content().iter().any(|c| c.symbol().starts_with('\x1b'));
        let has_placeholder_frame = (0..24)
            .map(|y| (0..70).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .any(|row| row.contains("cat.png"));
        if has_pill && has_placeholder_frame && !has_apc {
            held_by_pill = true;
            break;
        }
    }
    assert!(
        held_by_pill,
        "untransmitted Kitty image must be held back when overlapped by corner pill"
    );

    // 3. Untransmitted Kitty image under Menu or QuickReact is held back on terminal.
    app.timeline.scroll = pic_scroll;
    app.images.forget_encoded();
    app.rooms[0].messages[20].item = Some(crate::model::ItemRef::Event("$k20".into()));
    app.timeline.selected = Some(20);
    app.perform(Action::React);
    assert!(matches!(
        app.modal,
        Some(crate::modal::Modal::QuickReact(_))
    ));
    assert!(background_covered(&app));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|c| !c.symbol().starts_with('\x1b')),
        "untransmitted Kitty image must not transmit while QuickReact is open on terminal"
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn sliced_picture_clipped_at_both_top_and_bottom_draws_kitty_and_halfblocks() {
    let info = remote_image("mxc://example.org/tall-sliced", Some((160, 200)));
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let full_size = (16, 10);
    // Viewport shows only rows 2..6 of the 10-row picture (clipped at both top and bottom).
    let area = Rect::new(2, 1, 16, 4);

    // 1. Kitty: carries virtual placement with explicit cell dimensions (c=16, r=10),
    //    no POSIX shared-memory transmission (t=s), and stays strictly inside `area`.
    let mut kitty_store = ImageStore::new(kitty());
    kitty_store.begin_frame();
    kitty_store.request(&info);
    kitty_store.on_loaded(&info.key, false, Ok(decoded(160, 200)));
    let mut terminal = Terminal::new(TestBackend::new(30, 10)).unwrap();
    terminal
        .draw(|frame| {
            draw_inline(
                frame,
                &mut kitty_store,
                &theme,
                Inline {
                    info: &info,
                    area,
                    skip: 2,
                    size: full_size,
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                },
            );
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let anchor = buffer.cell((area.x, area.y)).unwrap().symbol();
    assert!(
        anchor.starts_with('\x1b'),
        "expected kitty transmit at anchor: {anchor:?}"
    );
    assert!(
        anchor.contains("c=16") && anchor.contains("r=10"),
        "expected c=16,r=10 in {anchor:?}"
    );
    assert!(
        !anchor.contains("t=s"),
        "unexpected kitty shm medium in {anchor:?}"
    );
    // Cells outside the clipped area remain untouched blanks.
    assert_eq!(buffer.cell((area.x, area.y - 1)).unwrap().symbol(), " ");
    assert_eq!(buffer.cell((area.x, area.bottom())).unwrap().symbol(), " ");

    // 2. Halfblocks: fills every cell inside `area` without overflowing above or below.
    let mut hb_store = ImageStore::new(crate::images::Graphics::halfblocks());
    hb_store.begin_frame();
    hb_store.request(&info);
    hb_store.on_loaded(&info.key, false, Ok(decoded(160, 200)));
    let mut hb_term = Terminal::new(TestBackend::new(30, 10)).unwrap();
    hb_term
        .draw(|frame| {
            draw_inline(
                frame,
                &mut hb_store,
                &theme,
                Inline {
                    info: &info,
                    area,
                    skip: 2,
                    size: full_size,
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                },
            );
        })
        .unwrap();
    let hb_buf = hb_term.backend().buffer();
    let filled = (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let c = hb_buf.cell((x, y)).unwrap();
            c.symbol() != " " || c.bg != Color::Reset
        })
        .count();
    assert_eq!(filled, usize::from(area.width) * usize::from(area.height));
    assert_eq!(hb_buf.cell((area.x, area.y - 1)).unwrap().symbol(), " ");
    assert_eq!(hb_buf.cell((area.x, area.bottom())).unwrap().symbol(), " ");
}
