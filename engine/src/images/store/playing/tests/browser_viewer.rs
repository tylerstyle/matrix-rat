//! The browser's viewer: a picture that moves there takes the file that is there already, or
//! fetches it at once.

use super::*;

#[test]
fn browser_viewer_clears_inline_no_room_and_fetches_once() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    use crate::ui::image::draw_viewer;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let mut gif = moving("l5-no-room-viewer");
    gif.size = Some(400_000);
    app.images.request(&gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
        panic!("expected inline DecodeImage");
    };
    app.on_browser_image_decoded(id, Ok((120, 60)));

    let draw_inline_one = |app: &mut App| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info: &gif,
                        area: Rect::new(0, 0, SIZE.0, SIZE.1),
                        skip: 0,
                        size: SIZE,
                        play_mark: false,
                        gif_loop: false,
                        covered: false,
                    },
                );
            })
            .unwrap();
    };
    draw_inline_one(&mut app);
    let aid = app.picture_placements()[0].anim_id.unwrap();
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_browser_anim_no_room(aid);
    // Keep inline on screen right before opening viewer so `last_seen + 1 >= frame`.
    draw_inline_one(&mut app);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Open viewer: `open_viewer` clears `no_room` so the viewer fetches once immediately.
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    app.images.begin_frame();
    let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
    window
        .draw(|frame| {
            draw_viewer(frame, &mut app, Rect::new(0, 0, 40, 24));
        })
        .unwrap();
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);

    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid);
    app.images.begin_frame();
    window
        .draw(|frame| {
            draw_viewer(frame, &mut app, Rect::new(0, 0, 40, 24));
        })
        .unwrap();
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));
}

#[test]
fn browser_viewer_reuses_inline_blob_or_fetches_immediately() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    use crate::ui::image::draw_viewer;

    let draw_viewer_once = |app: &mut App| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_viewer(frame, app, Rect::new(0, 0, 40, 24));
            })
            .unwrap();
    };

    // 1. Viewer opened on a thumbnailed GIF with no inline blob fetches immediately (no REST wait).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::from_secs(3600);
    let mut gif = moving("viewer-direct-gif");
    gif.size = Some(400_000);
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    draw_viewer_once(&mut app);
    assert!(!app.picture_placements()[0].plays);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);
    let aid = app.picture_placements()[0].anim_id.unwrap();
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        app.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id, .. }] if *anim_id == aid
    ));
    app.on_browser_anim_stored(aid);
    draw_viewer_once(&mut app);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));

    // 2. Re-opening viewer reuses the exact same anim_id with zero extra fetches.
    app.images.close_viewer();
    let _ = app.take_os_requests();
    app.images.open_viewer(&gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: true,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid2, .. }] = app.take_os_requests()[..] else {
        panic!("expected second viewer DecodeImage");
    };
    app.on_browser_image_decoded(vid2, Ok((120, 60)));
    draw_viewer_once(&mut app);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid));
    assert!(app.images.take_browser_anim_requests().is_empty());
}
