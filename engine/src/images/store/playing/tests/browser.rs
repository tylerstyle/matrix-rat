//! The browser: what its part is told of each picture, which plays and which has a badge, and when
//! the whole file is fetched for one of which there is only a small picture.

use super::*;

/// What the browser's part is told of each picture, once it says that it plays them.
#[test]
fn the_browser_is_told_which_pictures_play() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;
    let plays = |browser: bool, mode: AnimatedImages, info: &ImageInfo, clicked: bool| {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        app.set_picture_animations(browser);
        app.images.set_animated_images(mode);
        app.images.request(info);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: info.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/png",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let requests = app.take_os_requests();
        let [OsRequest::DecodeImage { id, .. }] = requests.as_slice() else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(*id, Ok((120, 60)));
        if browser && mode != AnimatedImages::Off && info.mime.as_deref() == Some("image/gif") {
            let aid = app.images.anim_id_for(&info.key);
            app.on_browser_anim_stored(aid);
        }
        assert_eq!(app.images.start_on_click(info), clicked);
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    covered: false,
                    gif_loop: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
        // The frames are the page's to make: none are asked of the worker.
        assert!(app.images.take_animation_requests().is_empty());
        app.picture_placements()[0].plays
    };
    let cat = moving("cat");
    let still = remote_image("mxc://example.org/still", Some((120, 60)));
    assert!(plays(true, AnimatedImages::Auto, &cat, false));
    assert!(plays(true, AnimatedImages::Click, &cat, true));
    assert!(!plays(true, AnimatedImages::Off, &cat, false));
    assert!(!plays(true, AnimatedImages::Auto, &still, false));
    // Until then all of them stand still.
    assert!(!plays(false, AnimatedImages::Auto, &cat, false));
    assert!(!plays(false, AnimatedImages::Click, &cat, false));
}

#[test]
fn browser_reduced_motion_byte_cap_badge_and_full_anim_fetch() {
    use crate::app::{App, OsRequest};
    use crate::images::{BrowserAnim, BrowserAnimError};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_once = |app: &mut App, info: &ImageInfo, gif_loop: bool| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    gif_loop,
                    covered: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
    };

    // 1. Reduced motion treats Auto like Click (still + GIF badge; click plays; Off stays off).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.set_reduced_motion(true);
    let cat = moving("cat");
    app.images.request(&cat);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: cat.key.clone(),
        full: false,
        bytes: b"GIF89a...".to_vec(),
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    let cat_aid =
        anim_id.expect("small moving GIF keeps its blob on first fetch under stable anim_id");
    app.on_browser_anim_stored(cat_aid);
    app.on_browser_image_decoded(id, Ok((120, 60)));

    draw_once(&mut app, &cat, false);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Explicit click still plays even under reduced motion.
    assert!(app.images.start_on_click(&cat));
    draw_once(&mut app, &cat, false);
    assert!(app.picture_placements()[0].plays);
    assert_eq!(app.picture_placements()[0].anim_id, Some(cat_aid));
    assert!(!app.picture_placements()[0].gif_badge);

    // Off stays Off with no badge under reduced motion.
    app.images.set_animated_images(AnimatedImages::Off);
    draw_once(&mut app, &cat, false);
    assert!(!app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);

    // 2. Over byte cap shows GIF badge, refuses click-to-play and keeps no blob.
    let mut capped = App::demo();
    capped.set_platform(Platform::Browser);
    capped.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    capped.set_picture_animations(true);
    capped.set_browser_animation_limit(100);
    let mut big = moving("big");
    big.size = Some(500);
    capped.images.request(&big);
    capped.on_matrix(MatrixEvent::ImageBytes {
        key: big.key.clone(),
        full: false,
        bytes: vec![0; 150],
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = capped.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    assert_eq!(anim_id, None, "over-limit GIF must not retain blob");
    capped.on_browser_image_decoded(id, Ok((120, 60)));
    draw_once(&mut capped, &big, false);
    assert!(!capped.picture_placements()[0].plays);
    assert!(capped.picture_placements()[0].gif_badge);
    assert!(!capped.images.plays_on_click(&big));

    // 3. fi.mau.gif video thumbnail gets gif_badge = true, plays = false.
    let mut video_app = App::demo();
    video_app.set_platform(Platform::Browser);
    video_app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    video_app.set_picture_animations(true);
    let mut thumb = remote_image("mxc://example.org/mau", Some((120, 60)));
    thumb.animated = Some(false);
    video_app.images.request(&thumb);
    video_app.on_matrix(MatrixEvent::ImageBytes {
        key: thumb.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, .. }] = video_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    video_app.on_browser_image_decoded(id, Ok((120, 60)));
    draw_once(&mut video_app, &thumb, true);
    assert!(!video_app.picture_placements()[0].plays);
    assert!(video_app.picture_placements()[0].gif_badge);

    // 4. Thumbnailed GIF triggers one debounced BrowserAnim fetch and emits StoreAnimBlob;
    //    !moves marks still and never loops; Invalid never loops.
    let mut thumb_app = App::demo();
    thumb_app.set_platform(Platform::Browser);
    thumb_app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    thumb_app.set_picture_animations(true);
    thumb_app.set_browser_animation_limit(10 * 1024 * 1024);
    let mut gif = moving("thumb-gif");
    gif.size = Some(400_000);
    thumb_app.images.request(&gif);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    assert_eq!(anim_id, None);
    thumb_app.on_browser_image_decoded(id, Ok((120, 60)));
    // Wait past REST (200 ms) so debounced fetch triggers.
    thumb_app.images.playing.rest = Duration::ZERO;
    draw_once(&mut thumb_app, &gif, false);
    // Before the blob arrives, shows GIF badge and does not claim plays = true.
    assert!(!thumb_app.picture_placements()[0].plays);
    assert!(thumb_app.picture_placements()[0].gif_badge);
    let reqs = thumb_app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, gif.key);
    assert_eq!(reqs[0].max_bytes, 10 * 1024 * 1024);
    // Second draw does not re-request.
    draw_once(&mut thumb_app, &gif, false);
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());
    // Arriving animated bytes emit StoreAnimBlob under the stable anim_id.
    let expected_aid = thumb_app.picture_placements()[0].anim_id.unwrap();
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a!".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        thumb_app.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id: got, mime: "image/gif", .. }] if *got == expected_aid
    ));
    thumb_app.on_browser_anim_stored(expected_aid);
    draw_once(&mut thumb_app, &gif, false);
    assert!(thumb_app.picture_placements()[0].plays);
    assert!(!thumb_app.picture_placements()[0].gif_badge);

    // Still response marks still and removes badge without looping.
    let mut still_webp = remote_image("mxc://example.org/still-webp", Some((120, 60)));
    still_webp.mime = Some("image/webp".to_owned());
    thumb_app.images.request(&still_webp);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: still_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: wid, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    thumb_app.on_browser_image_decoded(wid, Ok((120, 60)));
    draw_once(&mut thumb_app, &still_webp, false);
    assert_eq!(thumb_app.images.take_browser_anim_requests().len(), 1);
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: still_webp.key.clone(),
        result: Ok(BrowserAnim {
            bytes: Vec::new(),
            mime: "image/webp",
            moves: false,
        }),
    });
    draw_once(&mut thumb_app, &still_webp, false);
    assert!(
        !thumb_app
            .picture_placements()
            .iter()
            .any(|p| p.id == wid && (p.plays || p.gif_badge))
    );
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());

    // Invalid header response stays final and never loops.
    let mut err_gif = moving("err-gif");
    err_gif.size = Some(400_000);
    thumb_app.images.request(&err_gif);
    thumb_app.on_matrix(MatrixEvent::ImageBytes {
        key: err_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: eid, .. }] = thumb_app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    thumb_app.on_browser_image_decoded(eid, Ok((120, 60)));
    draw_once(&mut thumb_app, &err_gif, false);
    assert_eq!(thumb_app.images.take_browser_anim_requests().len(), 1);
    thumb_app.on_matrix(MatrixEvent::BrowserAnim {
        key: err_gif.key.clone(),
        result: Err(BrowserAnimError::Invalid),
    });
    draw_once(&mut thumb_app, &err_gif, false);
    assert!(thumb_app.images.take_browser_anim_requests().is_empty());
}

#[test]
fn browser_static_full_file_never_refetches_but_thumbnail_does() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_once = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                let inline = Inline {
                    info,
                    area: Rect::new(0, 0, SIZE.0, SIZE.1),
                    skip: 0,
                    size: SIZE,
                    play_mark: false,
                    gif_loop: false,
                    covered: false,
                };
                draw_inline(frame, &mut app.images, &app.theme, inline);
            })
            .unwrap();
    };

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    // 1. Static full WebP (`from_full: true, moves: false`) emits zero BrowserAnimRequests.
    let mut full_webp = remote_image("mxc://example.org/full-static-webp", Some((120, 60)));
    full_webp.mime = Some("image/webp".to_owned());
    app.images.request(&full_webp);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: full_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/webp",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id: wid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for full WebP");
    };
    app.on_browser_image_decoded(wid, Ok((120, 60)));
    draw_once(&mut app, &full_webp);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(
        !app.picture_placements()
            .iter()
            .any(|p| p.id == wid && (p.plays || p.gif_badge))
    );

    // 2. Single-frame full GIF (`from_full: true, moves: false`) emits zero BrowserAnimRequests.
    let full_gif = moving("full-single-gif");
    app.images.request(&full_gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: full_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id: gid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for full GIF");
    };
    app.on_browser_image_decoded(gid, Ok((120, 60)));
    draw_once(&mut app, &full_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(
        !app.picture_placements()
            .iter()
            .any(|p| p.id == gid && (p.plays || p.gif_badge))
    );

    // 3. Thumbnail (`from_full: false, moves: false`) still schedules one debounced fetch.
    let mut thumb_webp = remote_image("mxc://example.org/thumb-webp", Some((120, 60)));
    thumb_webp.mime = Some("image/webp".to_owned());
    app.images.request(&thumb_webp);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: thumb_webp.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: tid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for thumb WebP");
    };
    app.on_browser_image_decoded(tid, Ok((120, 60)));
    draw_once(&mut app, &thumb_webp);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, thumb_webp.key);

    // 4. Viewer thumbnail (`full: true, from_full: false, moves: false`) does NOT mark a
    //    large animated GIF permanently still before inline fetches the full file.
    let viewer_gif = moving("viewer-thumb-gif");
    app.images.open_viewer(&viewer_gif);
    let _ = app.images.take_requests();
    app.on_matrix(MatrixEvent::ImageBytes {
        key: viewer_gif.key.clone(),
        full: true,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: vid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for viewer thumb GIF");
    };
    app.on_browser_image_decoded(vid, Ok((120, 60)));
    app.images.close_viewer();
    let _ = app.take_os_requests();
    app.images.request(&viewer_gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: viewer_gif.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: ivid, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage for inline thumb GIF");
    };
    app.on_browser_image_decoded(ivid, Ok((120, 60)));
    draw_once(&mut app, &viewer_gif);
    let reqs = app.images.take_browser_anim_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].key, viewer_gif.key);
}
