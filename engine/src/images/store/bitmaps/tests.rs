use crate::app::OsRequest;
use crate::images::store::small::{Small, SmallState};
use crate::images::store::viewer::ViewerState;
use crate::images::store::{CACHE_ENTRIES, Entry, ImageStore, State, ViewerContent};
use crate::images::testing::remote_image;
use crate::images::{BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, Graphics};
use crate::platform::Platform;
use crate::time::Instant;

#[test]
fn browser_bitmap_lifecycle_decodes_samples_reconciles_and_releases_without_leaks() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_pictures(false);

    // 1. Inline decode -> SampleBitmapRgba -> halfblocks ready -> eviction releases id.
    let info = remote_image("mxc://example.org/secret-inline", None);
    store.begin_frame();
    store.request(&info);
    assert_eq!(store.take_requests().len(), 1);
    assert!(store.is_loading(&info.key));

    store.on_image_bytes(
        &info.key,
        false,
        vec![1, 2, 3, 4],
        "image/webp",
        (400, 200),
        (160, 80),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    assert_eq!(reqs.len(), 1);
    let OsRequest::DecodeImage {
        id: inline_id,
        mime,
        target,
        ..
    } = &reqs[0]
    else {
        panic!("expected DecodeImage, got {reqs:?}");
    };
    let inline_id = *inline_id;
    assert_eq!(*mime, "image/webp");
    assert_eq!(*target, (160, 80));

    // Simulate browser returning EXIF-rotated portrait bitmap (80x160) -> reconciles
    // oriented `learned` dimensions to (200, 400) and requests SampleBitmapRgba.
    assert!(store.on_browser_image_decoded(inline_id, Ok((80, 160))));
    assert_eq!(store.learned.get(&info.key), Some(&(200, 400)));
    assert!(store.is_loading(&info.key));
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::SampleBitmapRgba {
            id: inline_id,
            max: BROWSER_THUMBNAIL_PIXELS,
        }]
    );

    let rgba = vec![200u8; 80 * 120 * 4];
    assert!(store.on_browser_image_rgba(inline_id, 80, 120, rgba));
    assert!(!store.is_loading(&info.key));
    assert!(store.inline(&info.key, (8, 6), false).is_some());

    // Replacing the entry via re-load emits ReleaseImages([inline_id]).
    store.begin_frame();
    store.insert(
        &info.key,
        State::Loading {
            since: Instant::now(),
        },
    );
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![inline_id])]
    );

    // 2. Eviction (over CACHE_ENTRIES) releases evicted bitmap IDs without leaks.
    let mut live_ids = Vec::new();
    let mut evicted_released = Vec::new();
    for n in 0..(CACHE_ENTRIES + 5) {
        store.begin_frame();
        let k = format!("mxc://example.org/ev-{n}");
        let img = remote_image(&k, Some((160, 120)));
        store.request(&img);
        store.on_image_bytes(
            &k,
            false,
            vec![9],
            "image/png",
            (160, 120),
            (160, 120),
            false,
            false,
        );
        let mut decode_id = None;
        for req in store.take_os_requests() {
            match req {
                OsRequest::DecodeImage { id, .. } => decode_id = Some(id),
                OsRequest::ReleaseImages(ids) => evicted_released.extend(ids),
                _ => {}
            }
        }
        let id = decode_id.expect("expected DecodeImage");
        live_ids.push(id);
        assert!(store.on_browser_image_decoded(id, Ok((160, 120))));
        for req in store.take_os_requests() {
            if let OsRequest::ReleaseImages(ids) = req {
                evicted_released.extend(ids);
            }
        }
    }
    // `info.key` (`State::Loading`) occupies 1 slot that cannot be evicted, and the browser's
    // 16 MiB cache budget fits 218 entries of 160x120 (76 800 B each), so 43 oldest ready
    // entries (`live_ids[..43]`) are evicted across `CACHE_ENTRIES + 5` insertions.
    assert_eq!(evicted_released.len(), 43);
    for id in &evicted_released {
        assert!(live_ids[..43].contains(id));
    }

    // 3. Viewer open -> DecodeImage -> decoded -> SampleBitmapRgba -> close_viewer releases id.
    let v_info = remote_image("mxc://example.org/viewer-pic", Some((4032, 3024)));
    store.open_viewer(&v_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &v_info.key,
        true,
        vec![7, 8],
        "image/heif",
        (4032, 3024),
        (480, 360),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
        panic!("expected viewer DecodeImage");
    };
    let viewer_id = *viewer_id;
    assert!(store.on_browser_image_decoded(viewer_id, Ok((360, 480))));
    assert_eq!(store.viewer_pixels(), Some((3024, 4032)));
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::SampleBitmapRgba {
            id: viewer_id,
            max: BROWSER_FULL_PIXELS,
        }]
    );
    assert!(store.on_browser_image_rgba(viewer_id, 90, 120, vec![50u8; 90 * 120 * 4]));
    assert!(matches!(
        store.viewer_content((40, 20), false),
        ViewerContent::Ready(_)
    ));
    store.close_viewer();
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![viewer_id])]
    );

    // 4. In-flight decode cleared on logout -> late Ok(size) emits immediate ReleaseImages.
    let stale_info = remote_image("mxc://example.org/stale", Some((100, 100)));
    store.begin_frame();
    store.request(&stale_info);
    store.on_image_bytes(
        &stale_info.key,
        false,
        vec![1, 2],
        "image/png",
        (100, 100),
        (100, 100),
        false,
        false,
    );
    let mut stale_id = None;
    for req in store.take_os_requests() {
        match req {
            OsRequest::DecodeImage { id, .. } => stale_id = Some(id),
            OsRequest::ReleaseImages(ids) => evicted_released.extend(ids),
            _ => {}
        }
    }
    let stale_id = stale_id.expect("expected stale DecodeImage");
    store.clear();
    let cleared_releases: Vec<u64> = store
        .take_os_requests()
        .into_iter()
        .flat_map(|req| match req {
            OsRequest::ReleaseImages(ids) => ids,
            _ => Vec::new(),
        })
        .collect();
    let mut all_released: Vec<u64> = evicted_released
        .iter()
        .copied()
        .chain(cleared_releases.iter().copied())
        .collect();
    all_released.sort_unstable();
    live_ids.push(stale_id);
    live_ids.sort_unstable();
    assert_eq!(all_released, live_ids);
    assert!(!store.on_browser_image_decoded(stale_id, Ok((100, 100))));
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![stale_id])]
    );
}

#[test]
fn browser_metrics_updates_font_layout_rev_and_dynamic_decode_targets() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    assert!(store.browser_pictures());
    let rev0 = store.layout_rev;

    // 3x phone: 9.0156 x 18.0 px cell, 390 x 844 px viewport -> inline ~1082x648, viewer 1170x2048.
    store.set_browser_metrics(9.0156, 18.0, 3.0, (390.0, 844.0));
    assert_eq!(store.graphics.font, (9, 18));
    assert_eq!(store.layout_rev, rev0 + 1);
    assert_eq!(store.browser_decode_target(false), (1082, 648));
    assert_eq!(store.browser_decode_target(true), (1170, 2048));

    // Same rounded font does not bump layout_rev needlessly.
    store.set_browser_metrics(9.0156, 18.0, 3.0, (390.0, 844.0));
    assert_eq!(store.layout_rev, rev0 + 1);

    // Changing font size bumps layout_rev again.
    store.set_browser_metrics(12.0, 24.0, 2.0, (800.0, 600.0));
    assert_eq!(store.graphics.font, (12, 24));
    assert_eq!(store.layout_rev, rev0 + 2);
    assert_eq!(store.browser_decode_target(false), (960, 576));
    assert_eq!(store.browser_decode_target(true), (1600, 1200));

    // Disabling real pictures (`images = "halfblocks"`) restores small half-block targets.
    store.set_browser_pictures(false);
    assert!(!store.browser_pictures());
    assert_eq!(store.browser_decode_target(false), BROWSER_THUMBNAIL_PIXELS);
    assert_eq!(store.browser_decode_target(true), BROWSER_FULL_PIXELS);
}

#[test]
fn browser_bitmap_debug_redacts_keys_and_bytes() {
    let ev = crate::matrix::MatrixEvent::ImageBytes {
        key: "mxc://secret.example/private-media-id".into(),
        full: true,
        bytes: vec![0xAA; 1234],
        mime: "image/png",
        original: (4032, 3024),
        target: (480, 360),
        moves: false,
        from_full: false,
    };
    let ev_dbg = format!("{ev:?}");
    assert!(ev_dbg.contains("ImageBytes"), "{ev_dbg}");
    assert!(ev_dbg.contains("bytes_len: 1234"), "{ev_dbg}");
    assert!(ev_dbg.contains("4032x3024"), "{ev_dbg}");
    assert!(ev_dbg.contains("480x360"), "{ev_dbg}");
    assert!(!ev_dbg.contains("secret.example"), "{ev_dbg}");
    assert!(!ev_dbg.contains("private-media-id"), "{ev_dbg}");
    assert!(!ev_dbg.contains("170"), "{ev_dbg}"); // 0xAA

    let req_decode = OsRequest::DecodeImage {
        id: 42,
        bytes: vec![0xBB; 99],
        mime: "image/jpeg",
        original: (640, 480),
        target: (160, 120),
        anim_id: None,
    };
    let dec_dbg = format!("{req_decode:?}");
    assert!(dec_dbg.contains("DecodeImage"), "{dec_dbg}");
    assert!(dec_dbg.contains("bytes_len: 99"), "{dec_dbg}");
    assert!(dec_dbg.contains("image/jpeg"), "{dec_dbg}");
    assert!(!dec_dbg.contains("187"), "{dec_dbg}"); // 0xBB

    let req_blob = OsRequest::StoreAnimBlob {
        anim_id: 44,
        bytes: vec![0xCC; 55],
        mime: "image/gif",
    };
    let blob_dbg = format!("{req_blob:?}");
    assert!(blob_dbg.contains("StoreAnimBlob"), "{blob_dbg}");
    assert!(blob_dbg.contains("bytes_len: 55"), "{blob_dbg}");
    assert!(blob_dbg.contains("image/gif"), "{blob_dbg}");
    assert!(!blob_dbg.contains("204"), "{blob_dbg}"); // 0xCC

    let req_scale = OsRequest::DownscaleAvatar {
        id: 43,
        bytes: vec![0xDD; 77],
        mime: "image/webp",
        original: (2048, 2048),
        crop: true,
    };
    let scale_dbg = format!("{req_scale:?}");
    assert!(scale_dbg.contains("DownscaleAvatar"), "{scale_dbg}");
    assert!(scale_dbg.contains("bytes_len: 77"), "{scale_dbg}");
    assert!(scale_dbg.contains("image/webp"), "{scale_dbg}");
    assert!(scale_dbg.contains("crop: true"), "{scale_dbg}");
    assert!(!scale_dbg.contains("221"), "{scale_dbg}"); // 0xDD

    let req_rel = OsRequest::ReleaseImages(vec![7, 8]);
    let rel_dbg = format!("{req_rel:?}");
    assert!(rel_dbg.contains("ReleaseImages"), "{rel_dbg}");
    assert!(rel_dbg.contains("count: 2"), "{rel_dbg}");
}

#[test]
fn viewer_decode_ok_clears_inline_failed_entry_and_bumps_layout_rev() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

    let info = remote_image("mxc://example.org/retry-inline", Some((800, 600)));
    store.begin_frame();
    store.request(&info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &info.key,
        false,
        vec![1, 2],
        "image/png",
        (800, 600),
        (400, 300),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: inline_id, .. }] = reqs.as_slice() else {
        panic!("expected inline DecodeImage");
    };
    let inline_id = *inline_id;
    assert!(store.on_browser_image_decoded(inline_id, Err("decode failed".into())));
    assert!(matches!(
        store.entries.get(&info.key),
        Some(Entry {
            state: State::Failed(_),
            ..
        })
    ));

    store.open_viewer(&info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &info.key,
        true,
        vec![1, 2, 3],
        "image/png",
        (800, 600),
        (800, 600),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
        panic!("expected viewer DecodeImage");
    };
    let viewer_id = *viewer_id;
    let rev_before = store.layout_rev;
    assert!(store.on_browser_image_decoded(viewer_id, Ok((800, 600))));
    assert!(!store.entries.contains_key(&info.key));
    assert_eq!(store.layout_rev, rev_before + 1);
}

#[test]
fn release_inline_bitmaps_preserves_learned_viewer_avatars_and_emotes() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

    // 1. Ready inline bitmap with learned dimensions.
    let ready_info = remote_image("mxc://example.org/ready-inline", None);
    store.begin_frame();
    store.request(&ready_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &ready_info.key,
        false,
        vec![1],
        "image/png",
        (640, 480),
        (320, 240),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: ready_id, .. }] = reqs.as_slice() else {
        panic!("expected ready inline DecodeImage");
    };
    let ready_id = *ready_id;
    assert!(store.on_browser_image_decoded(ready_id, Ok((320, 240))));
    assert_eq!(store.learned.get(&ready_info.key), Some(&(640, 480)));

    // 2. Pending (in-flight) inline decode.
    let pending_info = remote_image("mxc://example.org/pending-inline", Some((200, 200)));
    store.begin_frame();
    store.request(&pending_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &pending_info.key,
        false,
        vec![2],
        "image/png",
        (200, 200),
        (200, 200),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [
        OsRequest::DecodeImage {
            id: pending_inline_id,
            ..
        },
    ] = reqs.as_slice()
    else {
        panic!("expected pending inline DecodeImage");
    };
    let pending_inline_id = *pending_inline_id;

    // 3. Ready viewer bitmap.
    let viewer_info = remote_image("mxc://example.org/viewer", Some((1200, 900)));
    store.open_viewer(&viewer_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &viewer_info.key,
        true,
        vec![3],
        "image/jpeg",
        (1200, 900),
        (800, 600),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
        panic!("expected viewer DecodeImage");
    };
    let viewer_id = *viewer_id;
    assert!(store.on_browser_image_decoded(viewer_id, Ok((800, 600))));

    // 4. Avatar and emote entries remain intact.
    store.request_avatar("mxc://example.org/av");
    store.emotes.items.insert(
        "mxc://example.org/em".to_owned(),
        Small {
            state: SmallState::Loading {
                since: Instant::now(),
            },
            used: store.frame,
            failures: 0,
            timeouts: 0,
        },
    );
    let _ = store.take_os_requests();

    store.release_inline_bitmaps();

    let mut released: Vec<u64> = store
        .take_os_requests()
        .into_iter()
        .flat_map(|req| match req {
            OsRequest::ReleaseImages(ids) => ids,
            _ => Vec::new(),
        })
        .collect();
    released.sort_unstable();
    let mut expected = vec![ready_id, pending_inline_id];
    expected.sort_unstable();
    assert_eq!(released, expected);

    assert!(!store.entries.contains_key(&ready_info.key));
    assert!(!store.pending_decodes.contains_key(&pending_inline_id));
    assert_eq!(store.learned.get(&ready_info.key), Some(&(640, 480)));
    assert!(matches!(
        store.viewer.as_ref().map(|v| &v.state),
        Some(ViewerState::Ready {
            bitmap_id: Some(id),
            ..
        }) if *id == viewer_id
    ));
    assert!(store.avatars.items.contains_key("mxc://example.org/av"));
    assert!(store.emotes.items.contains_key("mxc://example.org/em"));
}

#[test]
fn release_inline_bitmaps_drops_in_flight_loading_so_late_image_bytes_are_ignored() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

    // 1. Inline image requested (in-flight FetchImage at worker; NOT yet in pending_decodes).
    let fetching = remote_image("mxc://example.org/in-flight-fetch", Some((400, 300)));
    store.begin_frame();
    store.request(&fetching);
    let _ = store.take_requests();
    assert!(store.is_loading(&fetching.key));

    // 2. Queued inline request not yet drained + open viewer request (full = true).
    let queued = remote_image("mxc://example.org/queued-fetch", Some((200, 200)));
    store.request(&queued);
    let viewer = remote_image("mxc://example.org/viewer-loading", Some((800, 600)));
    store.open_viewer(&viewer);

    // Leave the room before worker replies.
    store.release_inline_bitmaps();

    // Queued inline FetchImage was dropped; viewer's full=true FetchImage stayed.
    let reqs = store.take_requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].full);
    assert_eq!(reqs[0].key, viewer.key);

    // Both inline State::Loading entries are gone.
    assert!(!store.entries.contains_key(&fetching.key));
    assert!(!store.entries.contains_key(&queued.key));

    // Late MatrixEvent::ImageBytes for the left room is ignored (no DecodeImage emitted).
    store.on_image_bytes(
        &fetching.key,
        false,
        vec![1, 2, 3],
        "image/png",
        (400, 300),
        (320, 240),
        false,
        false,
    );
    assert!(store.take_os_requests().is_empty());
    assert!(store.pending_decodes.is_empty());
    assert!(!store.entries.contains_key(&fetching.key));

    // Late ImageBytes for the still-open viewer still decodes normally.
    store.on_image_bytes(
        &viewer.key,
        true,
        vec![4, 5, 6],
        "image/png",
        (800, 600),
        (800, 600),
        false,
        false,
    );
    assert!(matches!(
        store.take_os_requests().as_slice(),
        [OsRequest::DecodeImage { .. }]
    ));
}

#[test]
fn halfblocks_mode_releases_browser_image_bitmap_once_rgba_is_sampled() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_pictures(false); // `images = "halfblocks"`

    // 1. Inline image: decode -> sample RGBA -> releases ImageBitmap immediately.
    let inline_info = remote_image("mxc://example.org/hb-inline", Some((160, 120)));
    store.begin_frame();
    store.request(&inline_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &inline_info.key,
        false,
        vec![1, 2, 3],
        "image/png",
        (160, 120),
        (160, 120),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: inline_id, .. }] = reqs.as_slice() else {
        panic!("expected DecodeImage, got {reqs:?}");
    };
    let inline_id = *inline_id;
    assert!(store.on_browser_image_decoded(inline_id, Ok((160, 120))));
    let _ = store.take_os_requests(); // SampleBitmapRgba

    let rgba = vec![200u8; 4 * 4 * 4];
    assert!(store.on_browser_image_rgba(inline_id, 4, 4, rgba.clone()));
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![inline_id])],
        "halfblocks mode must close inline ImageBitmap right after RGBA sampling"
    );
    // Inline entry remains ready for halfblock rendering without a lingering bitmap_id.
    assert!(matches!(
        store.entries.get(&inline_info.key),
        Some(Entry {
            state: State::Ready {
                pixels: Some(_),
                bitmap_id: None,
                ..
            },
            ..
        })
    ));

    // 2. Viewer image: decode -> sample RGBA -> releases ImageBitmap immediately too.
    let viewer_info = remote_image("mxc://example.org/hb-viewer", Some((480, 360)));
    store.open_viewer(&viewer_info);
    let _ = store.take_requests();
    store.on_image_bytes(
        &viewer_info.key,
        true,
        vec![4, 5, 6],
        "image/png",
        (480, 360),
        (480, 360),
        false,
        false,
    );
    let reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
        panic!("expected viewer DecodeImage, got {reqs:?}");
    };
    let viewer_id = *viewer_id;
    assert!(store.on_browser_image_decoded(viewer_id, Ok((480, 360))));
    let _ = store.take_os_requests(); // SampleBitmapRgba

    assert!(store.on_browser_image_rgba(viewer_id, 4, 4, rgba));
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![viewer_id])],
        "halfblocks mode must close viewer ImageBitmap right after RGBA sampling"
    );

    // 3. Leaving a room in halfblocks mode drops sampled inline entries (`L4`) while
    // preserving learned dimensions and any open halfblocks viewer.
    store.release_inline_bitmaps();
    assert!(
        !store.entries.contains_key(&inline_info.key),
        "halfblocks inline sampled entry must be dropped on room leave in the browser"
    );
    assert_eq!(store.learned.get(&inline_info.key), Some(&(160, 120)));
    assert!(
        store.viewer.is_some(),
        "open halfblocks viewer must survive inline room-leave cleanup"
    );
}
