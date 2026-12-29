//! Pictures in the browser app, which the page decodes and draws: what it is asked for, and what
//! is done with one that is too large.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{KEY, app_with, click, fetches, frame, key, picture, picture_cells, row_of, screen};
use crate::app::App;
use crate::images::testing::{decoded, remote_image};
use crate::images::{Graphics, ImageStore};
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, SyncStatus};
use crate::model::{ImageInfo, Message, Room, RoomKind};

#[test]
fn browser_progressively_encodes_pictures_and_keeps_cache_on_height_resize() {
    let messages: Vec<Message> = (0..5)
        .map(|n| {
            picture(
                &format!("p{n}"),
                remote_image(&format!("mxc://example.org/p{n}"), Some((160, 60))),
            )
        })
        .collect();
    let (mut app, mut terminal, _commands) = app_with(Graphics::halfblocks(), messages);
    app.set_platform(crate::platform::Platform::Browser);
    terminal.backend_mut().resize(80, 45);
    app.on_event(InputEvent::Resize(80, 45));
    frame(&mut app, &mut terminal);
    for n in 0..5 {
        app.on_matrix(MatrixEvent::Image {
            key: format!("mxc://example.org/p{n}"),
            full: false,
            result: Ok(decoded(160, 60)),
        });
    }
    // First frame encodes at most BROWSER_ENCODE_PER_FRAME pictures and marks dirty
    // so the shell schedules the next animation frame.
    app.dirty = false;
    frame(&mut app, &mut terminal);
    let first_cells = picture_cells(terminal.backend().buffer()).len();
    assert!(first_cells > 0);
    assert!(
        app.dirty,
        "remaining pictures should schedule another frame"
    );

    // Subsequent frames fill in all remaining pictures and settle cleanly.
    let mut frames = 1;
    while app.take_dirty() {
        frame(&mut app, &mut terminal);
        frames += 1;
        assert!(frames <= 5, "progressive encoding did not settle");
    }
    let all_cells = picture_cells(terminal.backend().buffer()).len();
    assert!(all_cells > first_cells);

    // A height-only resize (like opening a phone keyboard) keeps the timeline width
    // unchanged, so cached half-block encodings stay warm and do not re-encode.
    terminal.backend_mut().resize(80, 35);
    app.on_event(InputEvent::Resize(80, 35));
    app.dirty = false;
    frame(&mut app, &mut terminal);
    assert!(
        !app.dirty,
        "cached half-block encodings should not trigger progressive re-encode on height-only resize"
    );
}

#[test]
fn browser_oversized_picture_shows_placeholder_and_still_allows_save() {
    let mut info = remote_image(KEY, Some((4032, 3024)));
    info.name = "phone-photo.jpg".into();
    info.size = Some(2_200_000);
    let (mut app, mut terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![picture("1", info)]);
    app.set_platform(crate::platform::Platform::Browser);
    frame(&mut app, &mut terminal);
    fetches(&mut commands);

    // Simulated browser decode limit refusal (e.g. encrypted 12 MP photo without thumbnail).
    let reason = crate::images::DecodeLimits::BROWSER.too_large_reason;
    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: false,
        result: Err(reason.to_owned()),
    });
    frame(&mut app, &mut terminal);
    assert!(
        screen(&terminal).contains("phone-photo.jpg — too large to show here"),
        "{}",
        screen(&terminal)
    );
    assert!(picture_cells(terminal.backend().buffer()).is_empty());

    // Save still downloads the original file from the timeline.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('s')));
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("Saving phone-photo.jpg"));
    let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(
        sent.iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
        "Save must still work when inline decode was refused"
    );

    // Opening the viewer also reports "too large to show here" when full decode is refused,
    // and Save inside the viewer still works once the previous save completes.
    app.saving.clear();
    app.on_event(key(KeyCode::Char('o')));
    assert!(app.images.viewer_open());
    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: true,
        result: Err(reason.to_owned()),
    });
    frame(&mut app, &mut terminal);
    assert!(
        screen(&terminal).contains("phone-photo.jpg: too large to show here"),
        "{}",
        screen(&terminal)
    );
    app.on_event(key(KeyCode::Char('s')));
    let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(
        sent.iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
        "Save must still work from the viewer when decode was refused"
    );
}

#[test]
fn browser_skips_download_for_oversized_encrypted_picture_without_thumbnail_and_allows_save() {
    use std::io::{Cursor, Read};

    use matrix_sdk::ruma::MxcUri;
    use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypted = |url: &str| {
        let mut input = Cursor::new(b"x");
        let mut enc = AttachmentEncryptor::new(&mut input);
        let mut cipher = Vec::new();
        enc.read_to_end(&mut cipher).unwrap();
        let keys = enc.finish();
        MediaSource::Encrypted(Box::new(EncryptedFile::new(
            <&MxcUri>::from(url).to_owned(),
            keys.encryption_info,
            keys.hashes,
        )))
    };
    let make_encrypted =
        |key: &str, name: &str, mime: Option<&str>, dims: Option<(u32, u32)>, has_thumb: bool| {
            ImageInfo {
                key: key.into(),
                source: crate::model::ImageSource::Matrix(Box::new(crate::model::MediaRef {
                    full: encrypted(key),
                    thumbnail: has_thumb.then(|| (encrypted(&format!("{key}-t")), Some(90_000))),
                })),
                name: name.into(),
                caption: None,
                dimensions: dims,
                size: Some(2_200_000),
                mime: mime.map(str::to_owned),
                sticker: false,
                blurhash: None,
                animated: None,
            }
        };
    let app_on_platform = |platform: crate::platform::Platform, messages: Vec<Message>| {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.images = ImageStore::new(Graphics::halfblocks());
        app.set_platform(platform);
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.rooms[0].messages = messages;
        app.timeline.reached_start = true;
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        frame(&mut app, &mut terminal);
        (app, terminal, commands)
    };

    // 1. Browser: encrypted >50 MP PNG without thumbnail exceeds `DecodeLimits::BROWSER_BITMAP`
    //    and skips download immediately, showing "too large to show here" inline and
    //    in the viewer, while Save still works.
    let huge = make_encrypted(
        "mxc://example.org/huge",
        "screenshot.png",
        Some("image/png"),
        Some((8000, 8000)),
        false,
    );
    let (mut app, mut terminal, mut commands) = app_on_platform(
        crate::platform::Platform::Browser,
        vec![picture("1", huge.clone())],
    );
    assert!(
        fetches(&mut commands).is_empty(),
        "browser must not download oversized encrypted PNG without thumbnail"
    );
    assert!(
        screen(&terminal).contains("screenshot.png — too large to show here"),
        "{}",
        screen(&terminal)
    );
    assert!(picture_cells(terminal.backend().buffer()).is_empty());

    // Clicking the placeholder opens the viewer showing "too large to show here"
    // without issuing any FetchImage command either.
    let row = row_of(&terminal, "too large to show here") as u16;
    app.on_event(click(40, row));
    assert!(app.images.viewer_open());
    frame(&mut app, &mut terminal);
    assert!(
        fetches(&mut commands).is_empty(),
        "opening viewer must not download oversized encrypted PNG without thumbnail"
    );
    assert!(
        screen(&terminal).contains("screenshot.png: too large to show here"),
        "{}",
        screen(&terminal)
    );

    // Save still works from the viewer AND from the timeline.
    app.on_event(key(KeyCode::Char('s')));
    let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(
        sent.iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
        "Save from viewer must still download original"
    );
    app.saving.clear();
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    app.on_event(key(KeyCode::Char('s')));
    let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(
        sent.iter()
            .any(|cmd| matches!(cmd, MatrixCmd::SaveFile { open: false, .. })),
        "Save from timeline must still download original"
    );

    // 2. Browser: colossal 100 MP encrypted JPEG without thumbnail (exceeds even 1/8
    //    DCT scaling) also skips.
    let mega = make_encrypted(
        "mxc://example.org/mega",
        "mega.jpg",
        Some("image/jpeg"),
        Some((12000, 9000)),
        false,
    );
    let (_, terminal, mut commands) =
        app_on_platform(crate::platform::Platform::Browser, vec![picture("1", mega)]);
    assert!(fetches(&mut commands).is_empty());
    assert!(screen(&terminal).contains("mega.jpg — too large to show here"));

    // 3. Browser: cases that MUST still download (plain huge, encrypted 12 MP camera
    //    JPEG/PNG without thumbnail under BROWSER_BITMAP 50 MP, encrypted with sender
    //    thumb, encrypted PNG within limit, encrypted with missing dimensions).
    let cases = vec![
        remote_image("mxc://example.org/plain-huge", Some((4032, 3024))),
        make_encrypted(
            "mxc://example.org/enc-cam",
            "phone-photo.jpg",
            Some("image/jpeg"),
            Some((4032, 3024)),
            false,
        ),
        make_encrypted(
            "mxc://example.org/enc-png-12mp",
            "photo-12mp.png",
            Some("image/png"),
            Some((4032, 3024)),
            false,
        ),
        make_encrypted(
            "mxc://example.org/enc-thumb",
            "with-thumb.png",
            Some("image/png"),
            Some((4032, 3024)),
            true,
        ),
        make_encrypted(
            "mxc://example.org/enc-cap",
            "cap.png",
            Some("image/png"),
            Some((1200, 1000)),
            false,
        ),
        make_encrypted(
            "mxc://example.org/enc-none",
            "unknown.png",
            Some("image/png"),
            None,
            false,
        ),
    ];
    for info in cases {
        let name = info.name.clone();
        let (_, _, mut commands) =
            app_on_platform(crate::platform::Platform::Browser, vec![picture("1", info)]);
        assert_eq!(
            fetches(&mut commands),
            ["FetchImage(full: false)"],
            "{name} must not be skipped on Browser"
        );
    }

    // 4. Native Terminal: same huge encrypted photo without thumbnail is fetched normally.
    let (mut term_app, mut term_ui, mut term_commands) = app_on_platform(
        crate::platform::Platform::Terminal,
        vec![picture("1", huge)],
    );
    assert_eq!(
        fetches(&mut term_commands),
        ["FetchImage(full: false)"],
        "Terminal must not skip download for browser limits"
    );
    term_app.on_event(key(KeyCode::Up));
    term_app.on_event(key(KeyCode::Char('o')));
    frame(&mut term_app, &mut term_ui);
    assert_eq!(fetches(&mut term_commands), ["FetchImage(full: true)"]);
}
