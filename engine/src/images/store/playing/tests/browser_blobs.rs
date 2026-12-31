//! What becomes of a moving picture's file in the browser: it is dropped for others and fetched
//! again, there is no room for it, or it cannot be loaded. None of this may be asked for over and
//! over.

use super::*;

#[test]
fn browser_anim_eviction_paths_still_reload_and_not_ready_store() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let setup_app = || {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
        app.set_picture_animations(true);
        app.set_browser_animation_limit(10 * 1024 * 1024);
        app.images.playing.rest = Duration::ZERO;
        app
    };
    let draw_inline_one = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info,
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

    // Path 1: AnimBlobCache eviction notifies engine, restores GIF badge, and re-fetches cleanly.
    let mut app = setup_app();
    let mut gif1 = moving("m1-evict");
    gif1.size = Some(400_000);
    app.images.request(&gif1);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif1.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id1, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    app.on_browser_image_decoded(id1, Ok((120, 60)));
    draw_inline_one(&mut app, &gif1);
    let aid1 = app.picture_placements()[0].anim_id.unwrap();
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif1.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a1".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid1);
    draw_inline_one(&mut app, &gif1);
    assert!(app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);

    // Evicted from AnimBlobCache -> shows GIF badge again and re-requests full bytes.
    app.on_browser_anim_evicted(&[aid1]);
    draw_inline_one(&mut app, &gif1);
    assert!(!app.picture_placements()[0].plays);
    assert!(app.picture_placements()[0].gif_badge);
    let refetch = app.images.take_browser_anim_requests();
    assert_eq!(refetch.len(), 1);
    assert_eq!(refetch[0].key, gif1.key);

    // Path 2: Still bitmap eviction + thumbnail reload keeps playing via stable anim_id (0 re-fetch).
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: gif1.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a1".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    let _ = app.take_os_requests();
    app.on_browser_anim_stored(aid1);
    app.images.entries.clear();
    app.images.request(&gif1);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif1.key.clone(),
        full: false,
        bytes: vec![4, 5, 6],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id2, .. }] = app.take_os_requests()[..] else {
        panic!("expected reloaded DecodeImage");
    };
    assert_ne!(id1, id2);
    app.on_browser_image_decoded(id2, Ok((120, 60)));
    draw_inline_one(&mut app, &gif1);
    assert_eq!(app.picture_placements()[0].id, id2);
    assert_eq!(app.picture_placements()[0].anim_id, Some(aid1));
    assert!(app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Path 3: BrowserAnim arriving while entry is NOT Ready still emits StoreAnimBlob under anim_id.
    let mut app3 = setup_app();
    let gif3 = moving("m1-not-ready");
    let expected_aid3 = app3.images.anim_id_for(&gif3.key);
    assert!(!app3.images.entries.contains_key(&gif3.key));
    app3.on_matrix(MatrixEvent::BrowserAnim {
        key: gif3.key.clone(),
        result: Ok(BrowserAnim {
            bytes: b"GIF89a3".to_vec(),
            mime: "image/gif",
            moves: true,
        }),
    });
    assert!(matches!(
        app3.take_os_requests().as_slice(),
        [OsRequest::StoreAnimBlob { anim_id, mime: "image/gif", .. }] if *anim_id == expected_aid3
    ));
    app3.on_browser_anim_stored(expected_aid3);
    // Later thumbnail decode reuses that already-stored blob immediately.
    app3.images.request(&gif3);
    app3.on_matrix(MatrixEvent::ImageBytes {
        key: gif3.key.clone(),
        full: false,
        bytes: vec![1, 2, 3],
        mime: "image/jpeg",
        original: (120, 60),
        target: (120, 60),
        moves: false,
        from_full: false,
    });
    let [OsRequest::DecodeImage { id: id3, .. }] = app3.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    app3.on_browser_image_decoded(id3, Ok((120, 60)));
    draw_inline_one(&mut app3, &gif3);
    assert!(app3.picture_placements()[0].plays);
    assert!(app3.images.take_browser_anim_requests().is_empty());
}

#[test]
fn browser_anim_no_room_does_not_loop_and_retries_after_room_or_reentry() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnim;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let draw_many = |app: &mut App, infos: &[&ImageInfo]| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                for (row, info) in (0u16..).zip(infos) {
                    draw_inline(
                        frame,
                        &mut app.images,
                        &app.theme,
                        Inline {
                            info,
                            area: Rect::new(0, row * 4, SIZE.0, SIZE.1),
                            skip: 0,
                            size: SIZE,
                            play_mark: false,
                            gif_loop: false,
                            covered: false,
                        },
                    );
                }
            })
            .unwrap();
    };

    let gifs: Vec<ImageInfo> = ["g1", "g2", "g3", "g4"]
        .into_iter()
        .map(|name| {
            let mut g = moving(name);
            g.size = Some(400_000);
            g
        })
        .collect();
    for g in &gifs {
        app.images.request(g);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: g.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(id, Ok((120, 60)));
    }
    let refs: Vec<&ImageInfo> = gifs.iter().collect();
    let max_blobs = 3usize;
    let mut stored_count = 0usize;
    let mut total_requests = 0usize;

    for _ in 0..50 {
        draw_many(&mut app, &refs);
        let reqs = app.images.take_browser_anim_requests();
        total_requests += reqs.len();
        for req in reqs {
            app.on_matrix(MatrixEvent::BrowserAnim {
                key: req.key.clone(),
                result: Ok(BrowserAnim {
                    bytes: b"GIF89a!".to_vec(),
                    mime: "image/gif",
                    moves: true,
                }),
            });
            for os in app.take_os_requests() {
                if let OsRequest::StoreAnimBlob { anim_id, .. } = os {
                    if stored_count < max_blobs {
                        stored_count += 1;
                        app.on_browser_anim_stored(anim_id);
                    } else {
                        app.on_browser_anim_no_room(anim_id);
                    }
                }
            }
        }
    }
    assert_eq!(total_requests, 4, "extra GIF must NOT loop over 50 frames");
    let g4_placed = app.picture_placements()[3];
    assert!(!g4_placed.plays);
    assert!(g4_placed.gif_badge);

    // Leaving view for a frame and returning allows retrying g4 once.
    draw_many(&mut app, &refs[..3]);
    draw_many(&mut app, &refs);
    let after_reentry = app.images.take_browser_anim_requests();
    assert_eq!(after_reentry.len(), 1);
    assert_eq!(after_reentry[0].key, gifs[3].key);

    // Mark g4 no_room again, then verify eviction (room freeing) clears no_room.
    let g4_aid = g4_placed.anim_id.unwrap();
    let g1_aid = app.picture_placements()[0].anim_id.unwrap();
    app.on_browser_anim_no_room(g4_aid);
    draw_many(&mut app, &refs);
    assert!(app.images.take_browser_anim_requests().is_empty());
    app.on_browser_anim_evicted(&[g1_aid]);
    draw_many(&mut app, &refs);
    let after_evict = app.images.take_browser_anim_requests();
    assert_eq!(after_evict.len(), 2);
}

#[test]
fn browser_anim_transient_retries_after_retry_while_invalid_stays_final() {
    use crate::app::{App, OsRequest};
    use crate::images::BrowserAnimError;
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let draw_inline_one = |app: &mut App, info: &ImageInfo| {
        app.images.begin_frame();
        let mut window = Terminal::new(TestBackend::new(40, 24)).unwrap();
        window
            .draw(|frame| {
                draw_inline(
                    frame,
                    &mut app.images,
                    &app.theme,
                    Inline {
                        info,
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

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);
    app.images.playing.rest = Duration::ZERO;

    let mut t_gif = moving("transient-gif");
    t_gif.size = Some(400_000);
    let mut i_gif = moving("invalid-gif");
    i_gif.size = Some(400_000);
    for g in [&t_gif, &i_gif] {
        app.images.request(g);
        app.on_matrix(MatrixEvent::ImageBytes {
            key: g.key.clone(),
            full: false,
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            original: (120, 60),
            target: (120, 60),
            moves: false,
            from_full: false,
        });
        let [OsRequest::DecodeImage { id, .. }] = app.take_os_requests()[..] else {
            panic!("expected DecodeImage");
        };
        app.on_browser_image_decoded(id, Ok((120, 60)));
    }

    // Both request once.
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    draw_inline_one(&mut app, &i_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);

    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: i_gif.key.clone(),
        result: Err(BrowserAnimError::Invalid),
    });

    // Immediately after failure, neither retries.
    draw_inline_one(&mut app, &t_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    draw_inline_one(&mut app, &i_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // Once RETRY expires, Transient retries while Invalid stays final.
    app.images
        .playing
        .browser_anim_retry
        .insert(t_gif.key.clone(), Instant::now());
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    draw_inline_one(&mut app, &i_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());

    // In Click mode, Transient does NOT tight-loop, and explicit re-click retries immediately.
    app.images.set_animated_images(AnimatedImages::Click);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    assert!(app.images.start_on_click(&t_gif));
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
    app.on_matrix(MatrixEvent::BrowserAnim {
        key: t_gif.key.clone(),
        result: Err(BrowserAnimError::Transient),
    });
    draw_inline_one(&mut app, &t_gif);
    assert!(app.images.take_browser_anim_requests().is_empty());
    assert!(app.images.plays_on_click(&t_gif));
    assert!(app.images.start_on_click(&t_gif));
    draw_inline_one(&mut app, &t_gif);
    assert_eq!(app.images.take_browser_anim_requests().len(), 1);
}

#[test]
fn browser_anim_failed_load_marks_unplayable_without_badge() {
    use crate::app::{App, OsRequest};
    use crate::matrix::MatrixEvent;
    use crate::platform::Platform;

    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_metrics(9.0, 18.0, 2.0, (900.0, 600.0));
    app.set_picture_animations(true);
    app.set_browser_animation_limit(10 * 1024 * 1024);

    let gif = moving("bad-payload-gif");
    app.images.request(&gif);
    app.on_matrix(MatrixEvent::ImageBytes {
        key: gif.key.clone(),
        full: false,
        bytes: b"GIF89a!".to_vec(),
        mime: "image/gif",
        original: (120, 60),
        target: (120, 60),
        moves: true,
        from_full: true,
    });
    let [OsRequest::DecodeImage { id, anim_id, .. }] = app.take_os_requests()[..] else {
        panic!("expected DecodeImage");
    };
    let aid = anim_id.unwrap();
    app.on_browser_anim_stored(aid);
    app.on_browser_image_decoded(id, Ok((120, 60)));

    app.on_browser_anim_failed(aid);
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
    assert!(!app.picture_placements()[0].plays);
    assert!(!app.picture_placements()[0].gif_badge);
    assert_eq!(app.picture_placements()[0].anim_id, None);
    assert!(app.images.take_browser_anim_requests().is_empty());
}
