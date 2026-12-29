use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use super::*;
use crate::images::BlurHash;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::theme::DEFAULT_THEME;

/// The badge of a picture that could play, for one that covers five of its six rows.
#[test]
fn a_badge_goes_into_a_row_that_the_picture_covers_completely() {
    let on_screen = |skip: u16, rows: u16| badge_row(Rect::new(0, 10, 9, rows), skip, 5) - 10;
    assert_eq!(on_screen(0, 6), 4);
    // Cut by the edge of the chat: below, and above.
    assert_eq!(on_screen(0, 3), 2);
    assert_eq!(on_screen(3, 3), 1);
    // None of those is on screen, or there is none at all: the last one there is.
    assert_eq!(on_screen(5, 1), 0);
    assert_eq!(badge_row(Rect::new(0, 10, 9, 2), 0, 0), 11);
    assert_eq!(badge_row(Rect::new(0, 10, 9, 0), 0, 0), 10);
}

/// A video's preview picture of 160x90 pixels, in cells of 10x20: it covers four rows
/// and half of the fifth.
#[test]
fn a_video_preview_is_whole_beside_its_play_mark() {
    use crate::images::kitty_cells::shown_in;

    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let info = remote_image("mxc://example.org/video", Some((160, 90)));
    let mut app = App::demo();
    app.images = ImageStore::new(kitty());
    app.images.begin_frame();
    app.images.request(&info);
    app.images.on_loaded(&info.key, false, Ok(decoded(160, 90)));
    for skip in [0, 2] {
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let area = Rect::new(2, 1, 16, 5 - skip);
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                let inline = Inline {
                    info: &info,
                    area,
                    skip,
                    size: (16, 5),
                    play_mark: true,
                    gif_loop: false,
                    covered: false,
                };
                draw_inline(frame, &mut app.images, &theme, inline);
                // Something in the middle of the row above the mark's.
                let over = Rect::new(8, area.bottom() - 3, 3, 1);
                frame.render_widget(Clear, over);
                verify(frame, &mut app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        // In the last row that the picture covers.
        let mark = area.bottom() - 2;
        assert_eq!(buffer[(4, mark)].symbol(), "▶");
        let id = shown_in(buffer, area.x, area.y).unwrap().0;
        let mut parts = 0;
        for at in area.positions() {
            if let Some(shown) = shown_in(buffer, at.x, at.y) {
                let row = usize::from(at.y - area.y + skip);
                assert_eq!(shown, (id, row, usize::from(at.x - area.x)), "at {at:?}");
                parts += 1;
            }
        }
        assert_eq!(parts, usize::from(area.width * area.height) - 3 - 3);
    }
}

/// Draws the picture at both places, then checks the frame as `verify` does.
/// Gives the number of cells that carry a transmission.
fn draw_twice(
    terminal: &mut Terminal<TestBackend>,
    images: &mut ImageStore,
    info: &ImageInfo,
    at: [Rect; 2],
) -> usize {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    images.begin_frame();
    terminal
        .draw(|frame| {
            for area in at {
                let inline = Inline {
                    info,
                    area,
                    skip: 0,
                    size: (area.width, area.height),
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, images, &theme, inline);
            }
            let buffer = frame.buffer_mut();
            images.verify(|x, y| {
                buffer
                    .cell((x, y))
                    .is_some_and(|cell| cell.symbol().starts_with('\x1b'))
            });
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .iter()
        .filter(|cell| cell.symbol().starts_with('\x1b'))
        .count()
}

#[test]
fn a_picture_on_screen_twice_is_sent_once_and_kept() {
    // A sticker sent twice: two messages with the same picture.
    let info = remote_image("mxc://example.org/sticker", Some((160, 100)));
    let mut images = ImageStore::new(kitty());
    images.begin_frame();
    images.request(&info);
    images.on_loaded(&info.key, false, Ok(decoded(160, 100)));
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    let at = [Rect::new(2, 1, 16, 5), Rect::new(2, 10, 16, 5)];

    // The first copy carries the picture and the second refers to it: the terminal
    // keeps what it was sent.
    assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 1);
    assert!(images.cleanup_sequence(false).is_empty());
    // And it is not sent again.
    for _ in 0..2 {
        assert_eq!(draw_twice(&mut terminal, &mut images, &info, at), 0);
        assert!(images.cleanup_sequence(false).is_empty());
    }
}

/// The example of the BlurHash specification.
const HASH: &str = "LlMF%n00%#MwS|WCWEM{R*bbWBbH";

/// A picture whose sender gave a blurred preview.
fn blurred(key: &str, dimensions: (u32, u32)) -> ImageInfo {
    ImageInfo {
        blurhash: BlurHash::parse(HASH),
        ..remote_image(key, Some(dimensions))
    }
}

/// One frame with `info` in it, over a selected row, and what is then in the window.
fn frame_with(images: &mut ImageStore, theme: &Theme, inline: Inline) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    images.begin_frame();
    terminal
        .draw(|frame| {
            let row = Rect {
                x: 0,
                width: 60,
                ..inline.area
            };
            frame
                .buffer_mut()
                .set_style(row, theme.style(Role::MessageSelected));
            draw_inline(frame, images, theme, inline);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn row_of(buffer: &Buffer, area: Rect, row: u16) -> String {
    (area.left()..area.right())
        .map(|x| buffer[(x, area.y + row)].symbol())
        .collect()
}

/// The cells of `area` that are the preview's own, wherever it is drawn: coloured
/// upper halves, as what its hash decodes to.
fn of_the_preview(buffer: &Buffer, area: Rect, skip: u16, size: (u16, u16)) -> usize {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let mut wanted = Buffer::empty(buffer.area);
    ImageStore::new(crate::images::Graphics::off())
        .preview(&BlurHash::parse(HASH).unwrap(), size)
        .unwrap()
        .render(area, skip, &mut wanted, &theme);
    area.positions()
        .filter(|at| {
            let (is, wanted) = (&buffer[*at], &wanted[*at]);
            is.symbol() == "▀" && (is.fg, is.bg) == (wanted.fg, wanted.bg)
        })
        .count()
}

#[test]
fn a_blurred_preview_stands_where_a_picture_will_be() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let info = blurred("mxc://example.org/photo", (320, 240));
    let plain = remote_image("mxc://example.org/plain", Some((320, 240)));
    let area = Rect::new(2, 1, 20, 7);
    let inline = |info, play_mark| Inline {
        info,
        area,
        skip: 0,
        size: (20, 7),
        play_mark,
        covered: false,
        gif_loop: false,
    };
    for graphics in [kitty(), crate::images::Graphics::halfblocks()] {
        let mut images = ImageStore::new(graphics);
        let buffer = frame_with(&mut images, &theme, inline(&info, false));
        // It is still asked for, once.
        assert_eq!(images.take_requests().len(), 1);
        // The name with its loading indicator in the middle, on the background of its
        // row (a selected one here), and the preview everywhere else.
        assert_eq!(row_of(&buffer, area, 3), "▀▀▀▀ ⠋ cat.png ▀▀▀▀▀");
        for x in 6..17 {
            let cell = &buffer[(x, 4)];
            assert_eq!(cell.bg, theme.style(Role::MessageSelected).bg.unwrap());
            assert_eq!(cell.fg, theme.style(Role::Muted).fg.unwrap());
        }
        assert_eq!(of_the_preview(&buffer, area, 0, (20, 7)), 20 * 7 - 11);
        // Nothing beside it.
        assert_eq!(buffer[(1, 1)].symbol(), " ");
        assert_eq!(buffer[(22, 1)].symbol(), " ");
        assert_eq!(buffer[(2, 8)].symbol(), " ");
        // A video's play mark is drawn over it.
        let buffer = frame_with(&mut images, &theme, inline(&info, true));
        assert_eq!(row_of(&buffer, area, 6), "▀ ▶ ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀");
        // Without one, the frame.
        let buffer = frame_with(&mut images, &theme, inline(&plain, false));
        assert_eq!(row_of(&buffer, area, 0), "╭──────────────────╮");
        assert_eq!(row_of(&buffer, area, 3), "│    ⠋ cat.png     │");
    }
}

/// Partly scrolled out at the top, the rest of the preview is what is seen, not a
/// smaller one; and what is too small for a frame has its name at the start.
#[test]
fn a_blurred_preview_is_cut_off_where_the_picture_would_be() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let info = blurred("mxc://example.org/photo", (320, 240));
    let mut images = ImageStore::new(kitty());
    for (skip, height, names) in [(2, 5, 1), (3, 4, 1), (4, 3, 0), (6, 1, 0), (0, 3, 0)] {
        let area = Rect::new(2, 1, 20, height);
        let inline = Inline {
            info: &info,
            area,
            skip,
            size: (20, 7),
            play_mark: false,
            covered: false,
            gif_loop: false,
        };
        let buffer = frame_with(&mut images, &theme, inline);
        let whole = usize::from(20 * height);
        assert_eq!(
            of_the_preview(&buffer, area, skip, (20, 7)),
            whole - 11 * names,
            "{skip} rows scrolled out"
        );
        let screen: String = (0..height).map(|row| row_of(&buffer, area, row)).collect();
        assert_eq!(screen.contains(" ⠋ cat.png "), names == 1);
    }
    for (size, first) in [
        ((4, 3), "⠋ c…"),
        ((20, 2), "⠋ cat.png▀▀▀▀▀▀▀▀▀▀▀"),
        ((1, 1), "…"),
    ] {
        let area = Rect::new(2, 1, size.0, size.1);
        let inline = Inline {
            info: &info,
            area,
            skip: 0,
            size,
            play_mark: false,
            covered: false,
            gif_loop: false,
        };
        let buffer = frame_with(&mut images, &theme, inline);
        assert_eq!(row_of(&buffer, area, 0), first);
        let below = Rect::new(2, 2, size.0, size.1 - 1);
        assert_eq!(
            of_the_preview(&buffer, below, 1, size),
            usize::from(size.0 * (size.1 - 1))
        );
    }
}

/// Gone with the first frame the picture is in, and back when the cache lets go of
/// the picture's pixels: the preview is the message's, not the cache's.
#[test]
fn the_blurred_preview_comes_back_when_the_cache_drops_the_picture() {
    let theme = Theme::builtin(DEFAULT_THEME).unwrap();
    let info = blurred("mxc://example.org/photo", (640, 480));
    let area = Rect::new(2, 1, 20, 7);
    let mut images = ImageStore::new(kitty());
    let shown = |images: &mut ImageStore| {
        let inline = Inline {
            info: &info,
            area,
            skip: 0,
            size: (20, 7),
            play_mark: false,
            covered: false,
            gif_loop: false,
        };
        let buffer = frame_with(images, &theme, inline);
        (
            of_the_preview(&buffer, area, 0, (20, 7)),
            buffer[(2, 1)].symbol().starts_with('\x1b'),
        )
    };
    assert_eq!(shown(&mut images), (129, false));
    images.on_loaded(&info.key, false, Ok(decoded(640, 480)));
    assert_eq!(shown(&mut images), (0, true));
    images.take_requests();

    // Others, until its pixels had to go: 64 MiB hold some fifty of this size.
    for n in 0..80 {
        let other = remote_image(&format!("mxc://example.org/{n}"), Some((640, 480)));
        images.begin_frame();
        images.request(&other);
        images.on_loaded(&other.key, false, Ok(decoded(640, 480)));
    }
    images.take_requests();
    assert_eq!(shown(&mut images), (129, false));
    // It is on its way again, and there again when it arrives.
    assert_eq!(images.take_requests().len(), 1);
    images.on_loaded(&info.key, false, Ok(decoded(640, 480)));
    assert_eq!(shown(&mut images), (0, true));
}

/// Fewer colours: the nearest of them. None at all: the frame, since cells that differ
/// in nothing but their colours would say nothing.
#[test]
fn a_blurred_preview_keeps_to_the_colours_there_are() {
    let info = blurred("mxc://example.org/photo", (320, 240));
    let area = Rect::new(2, 1, 20, 7);
    let inline = || Inline {
        info: &info,
        area,
        skip: 0,
        size: (20, 7),
        play_mark: false,
        covered: false,
        gif_loop: false,
    };
    let mut images = ImageStore::new(crate::images::Graphics::halfblocks());
    let mut theme = Theme::builtin(DEFAULT_THEME).unwrap();
    theme.downgrade_to_256();
    let buffer = frame_with(&mut images, &theme, inline());
    assert_eq!(row_of(&buffer, area, 0), "▀".repeat(20));
    for at in area.positions() {
        let cell = &buffer[at];
        assert!(!matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)));
    }
    let mut theme = Theme::builtin(DEFAULT_THEME).unwrap();
    theme.strip_colors();
    let buffer = frame_with(&mut images, &theme, inline());
    assert_eq!(row_of(&buffer, area, 0), "╭──────────────────╮");
    assert_eq!(row_of(&buffer, area, 3), "│    ⠋ cat.png     │");
}

/// In the browser the picture's canvas lies over the cells: they are empty while it is
/// there, and hold the preview where something covers it.
#[test]
fn in_the_browser_the_blurred_preview_is_what_a_covered_picture_leaves() {
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    let info = blurred("mxc://example.org/photo", (320, 240));
    let area = Rect::new(4, 2, 20, 6);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut shown = |app: &mut App, covered: bool, over: Option<Rect>| {
        terminal
            .draw(|frame| {
                app.images.begin_frame();
                app.overlay_cutouts.clear();
                let inline = Inline {
                    info: &info,
                    area,
                    skip: 0,
                    size: (20, 6),
                    play_mark: false,
                    covered,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
                if let Some(over) = over {
                    crate::ui::add_overlay_cutout(frame, app, over);
                }
                verify(frame, app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (
            of_the_preview(buffer, area, 0, (20, 6)),
            app.picture_placements().len(),
        )
    };
    // Loading: with the name and its indicator on it.
    assert_eq!(shown(&mut app, false, None), (120 - 11, 0));
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: info.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/png",
        original: (320, 240),
        target: (320, 240),
        moves: false,
        from_full: false,
    });
    let requests = app.take_os_requests();
    let [crate::app::OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
        panic!("expected DecodeImage");
    };
    app.on_browser_image_decoded(*id, Ok((320, 240)));
    assert_eq!(shown(&mut app, false, None), (0, 1));
    // Covered flag: no canvas, the preview with the name alone.
    assert_eq!(shown(&mut app, true, None), (120 - 9, 0));
    // Partially covered by a cutout: canvas stays mounted behind `#avatars` clip-path.
    let partial = Rect::new(10, 4, 15, 5);
    assert_eq!(shown(&mut app, false, Some(partial)), (0, 1));
    // Wholly covered by a cutout: canvas drops and the preview with the name comes back.
    assert_eq!(shown(&mut app, false, Some(area)), (120 - 9, 0));
}

/// An app with one message, `message`, open in a window of 80 by 24.
fn app_with(graphics: crate::images::Graphics, message: crate::model::Message) -> App {
    use crate::model::{Room, RoomKind};
    let mut app = App::demo();
    app.images = ImageStore::new(graphics);
    let mut room = Room::new("!pictures", "Pictures", RoomKind::Room);
    room.messages = vec![message];
    app.rooms = vec![room];
    app.active = 0;
    app
}

fn message_with(info: ImageInfo) -> crate::model::Message {
    crate::model::Message {
        id: "1".into(),
        item: Some(crate::model::ItemRef::Event("$1".into())),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:00".into(),
        day: "Today".into(),
        body: "🖼  cat.png".into(),
        image: Some(info),
        ..Default::default()
    }
}

fn window(app: &mut App) -> (String, Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    (
        format!("{}", terminal.backend()),
        terminal.backend().buffer().clone(),
    )
}

/// Whatever shows no picture shows no blurred one: that would still tell something of
/// what is in it. (Someone ignored has no messages at all, and a deleted message no
/// picture any more: see `matrix::rooms::reuse`.)
#[test]
fn a_picture_that_is_not_shown_has_no_blurred_preview_either() {
    use crate::images::Graphics;
    use crate::model::{Attachment, MediaKind, MsgKind};

    let info = blurred("mxc://example.org/photo", (320, 240));
    // As it is while it loads, so that the rest says something.
    let (screen, _) = window(&mut app_with(kitty(), message_with(info.clone())));
    assert!(screen.contains("▀▀▀▀"), "{screen}");

    // Pictures are off: the line that names it.
    let mut app = app_with(Graphics::off(), message_with(info.clone()));
    let (screen, _) = window(&mut app);
    assert!(!screen.contains('▀'), "{screen}");
    assert!(screen.contains("cat.png"), "{screen}");
    assert!(app.images.take_requests().is_empty());

    // It could not be had, or was too large to fetch: the line that says so.
    for video in [false, true] {
        let mut message = message_with(info.clone());
        if video {
            message.file = Some(Attachment {
                key: "mxc://example.org/clip".into(),
                name: "clip.mp4".into(),
                size: Some(4_096),
                kind: MediaKind::Video,
                source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                    "mxc://example.org/clip".into(),
                )),
                audio: None,
                mime: None,
                gif_loop: false,
            });
        }
        let mut app = app_with(kitty(), message);
        let (screen, _) = window(&mut app);
        assert!(screen.contains('▀'), "{screen}");
        app.images.on_loaded(&info.key, false, Err("gone".into()));
        let (screen, _) = window(&mut app);
        assert!(!screen.contains('▀'), "{screen}");
    }

    // Deleted: only that it was.
    let mut deleted = message_with(info.clone());
    deleted.kind = MsgKind::Redacted;
    deleted.body = "Message deleted".into();
    let (screen, _) = window(&mut app_with(kitty(), deleted));
    assert!(!screen.contains('▀'), "{screen}");
    assert!(screen.contains("Message deleted"), "{screen}");
}

/// The whole window: a picture on its way, one a video's, and the same scrolled up so
/// that its first rows are out of sight; then one too flat for a frame.
#[test]
fn blurred_previews_in_the_window_80x24() {
    use crate::model::{Attachment, MediaKind};

    let picture = message_with(blurred("mxc://example.org/photo", (320, 240)));
    let mut app = app_with(kitty(), picture);
    insta::assert_snapshot!("blurred_preview_80x24", window(&mut app).0);

    let mut video = message_with(blurred("mxc://example.org/poster", (640, 360)));
    video.file = Some(Attachment {
        key: "mxc://example.org/clip".into(),
        name: "clip.mp4".into(),
        size: Some(4_096),
        kind: MediaKind::Video,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            "mxc://example.org/clip".into(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    video.body = "🎞  clip.mp4 · 4 kB".into();
    let mut app = app_with(kitty(), video);
    insta::assert_snapshot!("blurred_preview_of_a_video_80x24", window(&mut app).0);

    // Text after it that leaves no room for all of it.
    let picture = message_with(blurred("mxc://example.org/photo", (320, 240)));
    let mut app = app_with(kitty(), picture);
    let lines: Vec<String> = (1..=14).map(|n| format!("line {n}")).collect();
    let text = crate::model::Message {
        id: "2".into(),
        item: Some(crate::model::ItemRef::Event("$2".into())),
        image: None,
        body: lines.join("\n"),
        ..app.rooms[0].messages[0].clone()
    };
    app.rooms[0].messages.push(text);
    insta::assert_snapshot!("blurred_preview_scrolled_out_80x24", window(&mut app).0);

    let flat = message_with(blurred("mxc://example.org/banner", (1600, 40)));
    let mut app = app_with(kitty(), flat);
    insta::assert_snapshot!("blurred_preview_unframed_80x24", window(&mut app).0);
}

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

/// On a phone the viewer dims the message field below the key bar. That must not stop a
/// GIF in the viewer (the OnePlus round of 1.9: none ever played there).
#[test]
fn on_a_phone_a_gif_in_the_viewer_may_move_although_the_message_field_is_dimmed() {
    use crate::action::Action;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    for (width, height, key_bar) in [(41, 45, true), (41, 23, true), (100, 30, false)] {
        let at = format!("{width}x{height}");
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (400.0, 800.0));
        app.set_key_bar(key_bar);
        app.images.set_browser_animations(true);
        let mut info = remote_image("mxc://example.org/moves", Some((360, 270)));
        info.animated = Some(true);
        app.images.open_viewer(&info);
        let _ = app.images.take_requests();
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: true,
            bytes: vec![1, 2, 3],
            mime: "image/gif",
            original: (360, 270),
            target: (360, 270),
            moves: true,
            from_full: true,
        });
        let requests = app.take_os_requests();
        let [
            crate::app::OsRequest::DecodeImage {
                id,
                anim_id: Some(anim),
                ..
            },
        ] = requests.as_slice()
        else {
            panic!("{at}: expected one DecodeImage of a moving picture");
        };
        app.on_browser_image_decoded(*id, Ok((360, 270)));
        app.on_browser_anim_stored(*anim);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut draw = |app: &mut App| {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        };
        draw(&mut app);
        assert_eq!(app.backdrop_dim().is_empty(), !key_bar, "{at}");
        assert_eq!(app.picture_placements().len(), 1, "{at}");
        assert!(app.picture_placements()[0].plays, "{at}");
        assert!(app.pictures_may_move(), "{at}");

        // Not under something that covers the viewer, nor in a chat that is dimmed.
        app.perform(Action::OpenPalette);
        draw(&mut app);
        assert!(!app.pictures_may_move(), "{at}");
        let mut chat = App::demo();
        chat.set_platform(Platform::Browser);
        chat.set_key_bar(key_bar);
        draw(&mut chat);
        assert!(chat.pictures_may_move(), "{at}");
        chat.perform(Action::OpenSettings);
        draw(&mut chat);
        assert!(!chat.pictures_may_move(), "{at}");
    }
}

#[test]
fn browser_viewer_places_picture_and_hides_when_covered_without_rgba() {
    use crate::action::Action;
    use crate::images::PictureKind;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    let info = remote_image("mxc://example.org/viewer-real", Some((800, 600)));
    app.images.open_viewer(&info);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: info.key.clone(),
        full: true,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (800, 600),
        target: (800, 600),
        moves: false,
        from_full: false,
    });
    let os_reqs = app.take_os_requests();
    let [crate::app::OsRequest::DecodeImage { id, .. }] = os_reqs.as_slice() else {
        panic!("expected viewer DecodeImage");
    };
    let id = *id;
    app.on_browser_image_decoded(id, Ok((800, 600)));
    assert!(app.take_os_requests().is_empty());

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(app.picture_placements().len(), 1);
    assert_eq!(app.picture_placements()[0].id, id);
    assert_eq!(app.picture_placements()[0].kind, PictureKind::Viewer);
    assert!(app.viewer_open());

    // Help on top of viewer drops the viewer placement without requesting RGBA.
    app.perform(Action::ToggleHelp);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.picture_placements().is_empty());
    assert!(app.take_os_requests().is_empty());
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

#[test]
fn viewer_download_original_pill_renders_clicks_and_omits_for_demo() {
    use crate::action::Action;
    use crate::files::SaveTo;
    use crate::input::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixCmd, MatrixHandle};
    use crate::model::{ImageInfo, ImageSource};
    use crate::platform::Platform;

    let click = |app: &mut App, x: u16, y: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: crate::input::KeyModifiers::NONE,
        }));
    };

    // 1. Matrix picture renders " Download original " at 36, 40, and 80 cols,
    //    never overlaps picture canvas, triggers SaveTo::Download on Browser and
    //    SaveTo::Dir on Terminal while keeping viewer_open(), and backdrop closes it.
    for platform in [Platform::Browser, Platform::Terminal] {
        for cols in [36u16, 40, 80] {
            let mut app = App::demo();
            app.set_platform(platform);
            let (handle, mut commands) = MatrixHandle::for_test();
            app.connect_for_test(handle);
            app.set_browser_metrics(9.0, 18.0, 1.0, (f64::from(cols) * 9.0, 540.0));
            let info = remote_image("mxc://example.org/dl-viewer", Some((800, 600)));
            app.images.open_viewer(&info);
            let _ = app.images.take_requests();

            let mut terminal = Terminal::new(TestBackend::new(cols, 24)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let screen = format!("{}", terminal.backend());
            assert!(
                screen.contains("Download original"),
                "{platform:?} at {cols} cols:\n{screen}"
            );
            if platform.is_browser() {
                assert!(screen.contains("Esc close"), "{screen}");
                assert!(!screen.contains("s download"), "{screen}");
            } else if cols >= 44 {
                assert!(screen.contains("s download"), "{screen}");
                assert!(screen.contains("system viewer"), "{screen}");
            } else {
                assert!(screen.contains("Esc close"), "{screen}");
                assert!(screen.contains("s save · O open"), "{screen}");
            }

            let btn = app
                .hits
                .rect_of(HitId::Do(Action::Save))
                .expect("Download original hit rect");
            click(&mut app, btn.x + 1, btn.y);
            assert!(app.viewer_open(), "clicking pill must keep viewer open");
            let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            let save = sent
                .iter()
                .find_map(|c| match c {
                    MatrixCmd::SaveFile { to, open, .. } => Some((to, *open)),
                    _ => None,
                })
                .expect("MatrixCmd::SaveFile sent");
            assert!(!save.1);
            match platform {
                Platform::Browser => assert!(matches!(save.0, SaveTo::Download)),
                Platform::Terminal => assert!(matches!(save.0, SaveTo::Dir(_))),
            }

            // Clicking backdrop outside the pill closes the viewer.
            click(&mut app, 2, 2);
            assert!(!app.viewer_open());
        }
    }

    // 2. Demo picture omits the "Download original" pill.
    let mut demo_app = App::demo();
    demo_app.set_platform(Platform::Browser);
    demo_app.images.open_viewer(&ImageInfo {
        key: crate::model::DEMO_IMAGE.into(),
        source: ImageSource::Demo,
        name: "palette.png".into(),
        caption: None,
        dimensions: Some((160, 100)),
        size: None,
        mime: None,
        sticker: false,
        blurhash: None,
        animated: None,
    });
    let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut demo_app))
        .unwrap();
    let screen = format!("{}", terminal.backend());
    assert!(!screen.contains("Download original"), "{screen}");
    assert!(demo_app.hits.rect_of(HitId::Do(Action::Save)).is_none());

    // 3. Narrow inner width (< 21, >= 12) falls back to " Download ".
    let mut narrow = App::demo();
    narrow.set_platform(Platform::Browser);
    narrow
        .images
        .open_viewer(&remote_image("mxc://example.org/narrow", Some((100, 100))));
    let mut terminal = Terminal::new(TestBackend::new(20, 12)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut narrow))
        .unwrap();
    let screen = format!("{}", terminal.backend());
    assert!(screen.contains("Download"), "{screen}");
    assert!(!screen.contains("Download original"), "{screen}");
    assert!(narrow.hits.rect_of(HitId::Do(Action::Save)).is_some());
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

#[test]
fn viewer_arrows_hits_styles_and_hints_at_desktop_and_phone_widths() {
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::model::{ItemRef, Message, Room, RoomKind};
    use crate::platform::Platform;

    let pic = |id: &str, name: &str| {
        let mut info = remote_image(&format!("mxc://example.org/{id}"), Some((320, 200)));
        info.name = name.to_owned();
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "alice".into(),
            time: "10:00".into(),
            day: "Today".into(),
            body: format!("🖼  {name}"),
            image: Some(info),
            ..Message::default()
        }
    };

    let mut app = App::demo();
    app.images = ImageStore::new(crate::images::Graphics::halfblocks());
    let mut room = Room::new("!v", "Viewer", RoomKind::Room);
    room.messages = vec![pic("1", "oldest.png"), pic("2", "newest.png")];
    app.rooms = vec![room];
    app.active = 0;
    app.timeline.selected = Some(1);
    app.perform(crate::action::Action::Open);
    assert!(app.viewer_open());

    // At newest (2/2): left `‹` is TitleFocused (older available), right `›` is Muted.
    for (width, height, platform) in [
        (80u16, 24u16, Platform::Terminal),
        (41u16, 24u16, Platform::Browser),
    ] {
        app.set_platform(platform);
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let screen = format!("{}", term.backend());
        assert!(screen.contains("2/2 · newest.png"), "{screen}");
        assert!(screen.contains("Esc close"), "{screen}");
        assert!(!screen.contains("Esc back"), "{screen}");
        assert_eq!(app.hits.at(2, height / 2), Some(HitId::ViewerStep(true)));
        assert_eq!(
            app.hits.at(width - 3, height / 2),
            Some(HitId::ViewerStep(false))
        );
        // `inner` is `y = 1..height-1`; with the Download button row at the bottom,
        // `pic_area` is `y = 1..height-2` (`height - 3` rows) so `middle = 1 + (height - 3) / 2`.
        let arrow_y = 1 + (height - 3) / 2;
        // Left arrow cell `‹` uses TitleFocused fg; right arrow cell `›` uses Muted fg.
        let left_cell = &buf[(2, arrow_y)];
        let right_cell = &buf[(width - 3, arrow_y)];
        assert_eq!(left_cell.symbol(), "‹");
        assert_eq!(right_cell.symbol(), "›");
        assert_eq!(
            left_cell.fg,
            app.theme.style(Role::TitleFocused).fg.unwrap()
        );
        assert_eq!(right_cell.fg, app.theme.style(Role::Muted).fg.unwrap());
    }

    // Step left to oldest (1/2): now `‹` is Muted and `›` is TitleFocused!
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Left,
        KeyModifiers::NONE,
    )));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let arrow_y = 1 + (24u16 - 3) / 2;
    assert_eq!(buf[(2, arrow_y)].symbol(), "‹");
    assert_eq!(buf[(77, arrow_y)].symbol(), "›");
    assert_eq!(
        buf[(2, arrow_y)].fg,
        app.theme.style(Role::Muted).fg.unwrap()
    );
    assert_eq!(
        buf[(77, arrow_y)].fg,
        app.theme.style(Role::TitleFocused).fg.unwrap()
    );
}
