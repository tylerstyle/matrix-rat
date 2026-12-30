use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::images::ImageStore;
use crate::images::testing::remote_image;
use crate::theme::Role;
use crate::ui::hit::HitId;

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

/// What gives way first is the name.
#[test]
fn the_name_of_a_picture_that_is_not_there_gives_way_to_the_reason() {
    let words = |name: &str, room| super::failed_words(name, "could not be loaded", room);
    let name = "IMG_20261224_181502.jpg";
    assert_eq!(words(name, 80), [format!("{name}: could not be loaded")]);
    assert_eq!(words(name, 33), ["IMG_2026122…: could not be loaded"]);
    assert_eq!(words(name, 26), ["could not be loaded"]);
    assert_eq!(words("a.png", 26), ["a.png: could not be loaded"]);
    assert_eq!(words(name, 12), ["could not be", "loaded"]);
    // One that is empty, or made of characters that nobody sees, does not take a place.
    for name in ["", "\u{200b}", "\u{200b}\u{2060}\u{feff}"] {
        assert_eq!(words(name, 80), ["could not be loaded"], "{name:?}");
        assert_eq!(words(name, 12), ["could not be", "loaded"], "{name:?}");
    }
}
