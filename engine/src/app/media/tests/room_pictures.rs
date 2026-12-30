//! The pictures of rooms in the list of rooms, and the coloured tile where there is none.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{app_with, frame, kitty_cells, picture_cells, row_of, screen};
use crate::action::Action;
use crate::app::App;
use crate::images::testing::{decoded, kitty};
use crate::images::{Graphics, ImageStore};
use crate::input::InputEvent;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary, SyncStatus};
use crate::model::{Room, RoomKind};

/// An app connected to a fake worker with `count` rooms, each with a picture.
fn app_with_rooms(
    graphics: Graphics,
    count: usize,
) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, mut terminal, commands) = app_with(graphics, Vec::new());
    let rooms = (0..count)
        .map(|n| RoomSummary {
            encrypted: false,
            id: format!("!r{n}"),
            name: format!("Room {n:02}"),
            category: RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: Some(format!("mxc://example.org/avatar{n}")),
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        })
        .collect();
    app.on_matrix(MatrixEvent::Rooms(rooms));
    frame(&mut app, &mut terminal);
    (app, terminal, commands)
}

fn avatar_fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::FetchAvatar { url } = command {
            seen.push(url);
        }
    }
    seen
}

fn avatar(n: usize, ok: bool) -> MatrixEvent {
    MatrixEvent::Avatar {
        url: format!("mxc://example.org/avatar{n}"),
        result: if ok {
            Ok(decoded(96, 96))
        } else {
            Err("could not be loaded".into())
        },
    }
}

#[test]
fn a_room_cut_by_the_edge_of_the_list_shows_half_its_picture() {
    let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 40);
    app.room_previews = true;
    frame(&mut app, &mut terminal);
    for n in 0..40 {
        app.on_matrix(avatar(n, true));
    }
    // Rows of picture cells per screen line, top to bottom.
    let lines = |terminal: &Terminal<TestBackend>| -> Vec<(u16, usize)> {
        let mut per_line: std::collections::BTreeMap<u16, usize> = Default::default();
        for (_, y, _) in kitty_cells(terminal.backend().buffer()) {
            *per_line.entry(y).or_default() += 1;
        }
        per_line.into_iter().collect()
    };
    // Whole rooms: every picture line has the four cells of one picture, and
    // lines come in pairs. Then scroll by a single line, so that the first room
    // loses its upper line and the last one its lower line.
    app.sidebar.scroll = 1;
    frame(&mut app, &mut terminal);
    let even = lines(&terminal);
    app.sidebar.scroll = 2;
    frame(&mut app, &mut terminal);
    let odd = lines(&terminal);
    for shown in [&even, &odd] {
        assert!(shown.iter().all(|(_, cells)| *cells == 4), "{shown:?}");
    }
    // Every line of the list below the heading carries a picture in both cases:
    // a half picture at an edge, not a blank or a bare tile.
    let list_lines = |shown: &Vec<(u16, usize)>| shown.len();
    assert_eq!(list_lines(&even), list_lines(&odd));
    let first_even = even.first().unwrap().0;
    let first_odd = odd.first().unwrap().0;
    assert_eq!(
        first_even, first_odd,
        "the top line has a picture either way"
    );
}

#[test]
fn room_pictures_replace_the_tile_for_visible_rows_only() {
    let (mut app, mut terminal, mut commands) = app_with_rooms(kitty(), 60);
    // Asked for once, and only for the rooms on screen: 25 rows of list below
    // the filter line and quick-filter chips, one of them the section title.
    let wanted = avatar_fetches(&mut commands);
    assert_eq!(wanted.len(), 24, "{wanted:?}");
    assert!(wanted.contains(&"mxc://example.org/avatar0".to_owned()));
    assert!(!wanted.contains(&"mxc://example.org/avatar40".to_owned()));
    frame(&mut app, &mut terminal);
    assert!(avatar_fetches(&mut commands).is_empty());

    // Until it is there, the tile with the initial.
    let row = row_of(&terminal, "Room 03") as u16;
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, row)].symbol(), "R");
    assert!(kitty_cells(buffer).is_empty());

    app.on_matrix(avatar(3, true));
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    // Exactly the tile's two cells, the picture itself travelling in the first.
    assert_eq!(cells.len(), 2);
    assert_eq!((cells[0].0, cells[0].1), (2, row));
    assert_eq!((cells[1].0, cells[1].1), (3, row));
    assert!(cells[0].2.starts_with("\x1b_G"));
    // The row is otherwise as before, and the others keep their tiles.
    assert!(screen(&terminal).contains("Room 03"));
    assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 2);
    assert!(!cells[0].2.contains('\x1b'));

    // A failure keeps the tile and says nothing.
    app.on_matrix(avatar(4, false));
    frame(&mut app, &mut terminal);
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 2);
    assert!(!screen(&terminal).contains("could not"));
    assert_eq!(terminal.backend().buffer()[(2, row + 1)].symbol(), "R");
    assert!(avatar_fetches(&mut commands).is_empty());

    // Scrolled: the picture moves with its row or leaves with it, and the rows
    // that come into view are asked for.
    app.sidebar.scroll = 2;
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!((cells.len(), cells[0].1), (2, row - 2));
    assert_eq!(avatar_fetches(&mut commands).len(), 2);
    app.sidebar.scroll = 30;
    frame(&mut app, &mut terminal);
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());

    // Filtered down to that room, it is shown again without being sent again.
    app.sidebar.scroll = 0;
    app.sidebar.filter = "Room 03".into();
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 2);
    assert!(!cells[0].2.contains('\x1b'));
    app.sidebar.filter.clear();
    avatar_fetches(&mut commands);

    // The room list hidden in a narrow window: nothing of it stays.
    terminal.backend_mut().resize(50, 20);
    app.on_event(InputEvent::Resize(50, 20));
    frame(&mut app, &mut terminal);
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());
    // Back: after a resize it is sent to the terminal again.
    terminal.backend_mut().resize(80, 30);
    app.on_event(InputEvent::Resize(80, 30));
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 2);
    assert!(cells[0].2.starts_with("\x1b_G"));
    app.images.cleanup_sequence(false);

    // Logging out forgets them and has the terminal free its copy.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert_eq!(
        app.images
            .cleanup_sequence(false)
            .matches("a=d,d=I")
            .count(),
        1
    );
    // One that was still on its way is ignored.
    app.on_matrix(avatar(5, true));
    assert!(app.images.take_avatar_requests().is_empty());
}

#[test]
fn a_room_picture_arriving_under_a_popup_waits_for_it_to_close() {
    let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
    app.perform(Action::ToggleHelp);
    app.on_matrix(avatar(0, true));
    frame(&mut app, &mut terminal);
    assert!(kitty_cells(terminal.backend().buffer()).is_empty());
    app.perform(Action::ToggleHelp);
    frame(&mut app, &mut terminal);
    let cells = kitty_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 2);
    assert!(cells[0].2.starts_with("\x1b_G"));
    // The highlight of the open room is still there around the picture.
    let row = cells[0].1;
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(1, row)].bg, buffer[(8, row)].bg);
    assert_eq!(
        buffer[(1, row)].bg,
        app.theme.style(crate::theme::Role::RoomActive).bg.unwrap()
    );
}

#[test]
fn two_rooms_sharing_a_picture_send_it_once() {
    let (mut app, mut terminal, _commands) = app_with_rooms(kitty(), 3);
    app.rooms[1].avatar = app.rooms[0].avatar.clone();
    app.on_matrix(avatar(0, true));
    frame(&mut app, &mut terminal);
    let transmissions = |terminal: &Terminal<TestBackend>| {
        kitty_cells(terminal.backend().buffer())
            .iter()
            .filter(|cell| cell.2.starts_with("\x1b_G"))
            .count()
    };
    // Both rooms show it (4 cells), the data travels in one of them.
    assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
    assert_eq!(transmissions(&terminal), 1);
    // And it stays sent: later frames neither delete nor repeat it.
    for _ in 0..3 {
        app.dirty = true;
        frame(&mut app, &mut terminal);
        assert_eq!(kitty_cells(terminal.backend().buffer()).len(), 4);
        assert_eq!(transmissions(&terminal), 0);
        assert!(app.images.cleanup_sequence(false).is_empty());
    }
}

#[test]
fn without_real_graphics_rooms_keep_their_tiles() {
    for graphics in [Graphics::halfblocks(), Graphics::off()] {
        let (mut app, mut terminal, mut commands) = app_with_rooms(graphics, 5);
        assert!(avatar_fetches(&mut commands).is_empty());
        app.on_matrix(avatar(0, true));
        frame(&mut app, &mut terminal);
        let row = row_of(&terminal, "Room 01") as u16;
        assert_eq!(terminal.backend().buffer()[(2, row)].symbol(), "R");
        assert!(picture_cells(terminal.backend().buffer()).is_empty());
    }
}

/// Discriminates `R3-2` at the `App` level: delivering an overflow/timeout
/// `AvatarScaleError::RetryLater` via `App::on_browser_avatar_scaled` keeps the room
/// avatar retryable so drawing after the backoff elapses emits a fresh
/// `MatrixCmd::FetchAvatar` (instead of staying Failed for the session).
#[test]
fn avatar_downscale_overflow_retries_at_app_level_after_backoff() {
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.images = ImageStore::new(Graphics::halfblocks());
    app.set_platform(crate::platform::Platform::Browser);
    let url = "mxc://example.org/bridged-gif";
    let mut room = Room::new("!a:example.org", "Bridged", RoomKind::Room);
    room.avatar = Some(url.to_owned());
    app.rooms = vec![room];
    app.active = 0;
    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();

    // 1. Initial draw requests the room's avatar.
    frame(&mut app, &mut terminal);
    let avatar_fetches = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                MatrixCmd::FetchAvatar { url } => Some(url),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(avatar_fetches(&mut commands), vec![url.to_owned()]);

    // 2. Worker delivers an animated GIF avatar -> App emits `OsRequest::DownscaleAvatar`.
    app.on_matrix(MatrixEvent::AvatarBytes {
        url: url.to_owned(),
        bytes: vec![0x47, 0x49, 0x46, 0x38, 0x39, 0x61],
        mime: "image/gif",
        original: (96, 96),
    });
    let scale_id = app
        .take_os_requests()
        .into_iter()
        .find_map(|req| match req {
            crate::app::OsRequest::DownscaleAvatar { id, .. } => Some(id),
            _ => None,
        })
        .expect("animated GIF avatar must request browser downscale");

    // 3. Browser shell reports queue overflow / job timeout (`RetryLater`).
    app.on_browser_avatar_scaled(scale_id, Err(crate::images::AvatarScaleError::RetryLater));
    assert!(!app.has_pending_avatar_rescale(scale_id));

    // Still in cooldown -> redraw does not re-fetch immediately.
    frame(&mut app, &mut terminal);
    assert!(avatar_fetches(&mut commands).is_empty());

    // 4. Once backoff elapses, tick marks dirty and the next draw re-fetches the avatar!
    app.images.expire_avatar_retry_for_test(url);
    app.dirty = false;
    app.on_tick();
    assert!(app.dirty, "elapsed avatar retry deadline must wake redraw");
    frame(&mut app, &mut terminal);
    assert_eq!(
        avatar_fetches(&mut commands),
        vec![url.to_owned()],
        "R3-2: overflow/timeout avatar must be fetched again after backoff"
    );
}
