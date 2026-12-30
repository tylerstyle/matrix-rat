use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::Clear;

use super::{Inline, badge_row, draw_inline};
use crate::app::App;
use crate::images::testing::{decoded, kitty, remote_image};
use crate::images::{BlurHash, ImageStore};
use crate::model::ImageInfo;
use crate::theme::{DEFAULT_THEME, Role, Theme};
use crate::ui::image::verify;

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
