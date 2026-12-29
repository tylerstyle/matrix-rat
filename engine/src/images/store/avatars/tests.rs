use super::{AVATAR_ENTRIES, BROWSER_AVATAR_BYTES, BROWSER_AVATAR_ENTRIES};
use crate::app::OsRequest;
use crate::images::store::small::{AVATAR_REENCODE_BYTES, AVATAR_TIMEOUT_RETRIES_MAX, SmallState};
use crate::images::store::{AvatarKind, AvatarScaleError, ImageStore};
use crate::images::testing::{decoded, kitty};
use crate::images::{Decoded, Graphics};
use crate::platform::Platform;
use crate::time::Instant;
use image::DynamicImage;
use ratatui::layout::Rect;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn room_pictures_have_their_own_limit() {
    let mut store = ImageStore::new(kitty());
    for n in 0..AVATAR_ENTRIES + 50 {
        store.begin_frame();
        let url = format!("mxc://x/{n}");
        assert!(store.avatar(&url, (2, 1), false).is_none());
        store.on_avatar(&url, Ok(decoded(96, 96)));
        assert!(store.avatar(&url, (2, 1), false).is_some());
    }
    assert_eq!(store.avatars.items.len(), AVATAR_ENTRIES);
    // The oldest are gone, their copies in the terminal are freed, and the
    // pictures in messages are not touched by any of it.
    assert!(!store.avatars.items.contains_key("mxc://x/0"));
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 50);
    assert!(store.entries.is_empty());
    assert_eq!(store.take_avatar_requests().len(), AVATAR_ENTRIES + 50);
}

#[test]
fn a_room_picture_is_made_for_each_size_it_is_drawn_at_and_kept() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://x/face";
    let delete = |id: Option<u32>| format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", id.unwrap());
    store.begin_frame();
    assert!(store.avatar(url, (2, 1), false).is_none());
    store.on_avatar(url, Ok(decoded(96, 96)));

    // Two cells by one in most places, four by two in the room list with room
    // previews: each has its own, made for its cells.
    let small = store.avatar(url, (2, 1), false).unwrap();
    assert_eq!(small.size, (2, 1));
    let small = small.kitty_id;
    let large = store.avatar(url, (4, 2), false).unwrap();
    assert_eq!(large.size, (4, 2));
    let large = large.kitty_id;
    assert_ne!(small, large);

    // Drawn at the one and the other in turn, as a narrow window going between
    // the room list and the chat does: neither is made again.
    for _ in 0..3 {
        store.begin_frame();
        assert_eq!(store.avatar(url, (4, 2), false).unwrap().kitty_id, large);
        store.begin_frame();
        assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
    }
    assert!(store.cleanup_sequence(false).is_empty());

    // A transmission that was painted over costs only the size it was for.
    store.sent_avatar(url, (4, 2), 3, 4);
    store.verify(|_, _| false);
    assert_eq!(store.cleanup_sequence(false), delete(large));
    assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
    let large = store.avatar(url, (4, 2), false).unwrap().kitty_id;

    // Three sizes are kept; a fourth pushes out the one drawn at longest ago, once
    // neither this frame nor the one before drew it.
    store.begin_frame();
    store.avatar(url, (3, 1), false).unwrap();
    store.avatar(url, (2, 1), false).unwrap();
    store.avatar(url, (3, 1), false).unwrap();
    assert!(store.cleanup_sequence(false).is_empty());
    store.begin_frame();
    store.avatar(url, (6, 3), false).unwrap();
    assert_eq!(store.cleanup_sequence(false), delete(large));
    assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
}

#[test]
fn a_room_picture_on_the_screen_is_not_pushed_out_by_another_size() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://x/face";
    let delete = |id: Option<u32>| format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", id.unwrap());
    store.begin_frame();
    assert!(store.avatar(url, (2, 1), false).is_none());
    store.on_avatar(url, Ok(decoded(96, 96)));

    // Four sizes in one frame, one more than are kept: all four are on the
    // screen, so none is deleted, and each keeps the one made for it.
    store.begin_frame();
    let sizes = [(2, 1), (4, 2), (3, 1), (6, 3)];
    let ids: Vec<_> = sizes
        .iter()
        .map(|&cells| store.avatar(url, cells, false).unwrap().kitty_id)
        .collect();
    for (&cells, &id) in sizes.iter().zip(&ids) {
        assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
    }
    assert!(store.cleanup_sequence(false).is_empty());

    // The next frames draw all four again: none is made, sent or deleted again,
    // though the first drawn in a frame finds the others drawn in the last.
    for _ in 0..3 {
        store.begin_frame();
        for (&cells, &id) in sizes.iter().zip(&ids) {
            assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
        }
        assert!(store.cleanup_sequence(false).is_empty());
    }

    // A frame that draws fewer keeps the others, which the frame before drew; in
    // the frame after, the one drawn at longest ago goes.
    store.begin_frame();
    store.avatar(url, (6, 3), false).unwrap();
    assert!(store.cleanup_sequence(false).is_empty());
    store.begin_frame();
    store.avatar(url, (6, 3), false).unwrap();
    assert_eq!(store.cleanup_sequence(false), delete(ids[0]));
    for (&cells, &id) in sizes.iter().zip(&ids).skip(1) {
        assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
    }
    assert!(store.cleanup_sequence(false).is_empty());
}

#[test]
fn a_size_of_a_room_picture_that_cannot_be_made_pushes_out_none() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://x/face";
    store.begin_frame();
    assert!(store.avatar(url, (2, 1), false).is_none());
    store.on_avatar(url, Ok(decoded(96, 96)));
    let sizes = [(2, 1), (4, 2), (3, 1)];
    let ids: Vec<_> = sizes
        .iter()
        .map(|&cells| store.avatar(url, cells, false).unwrap().kitty_id)
        .collect();

    // As many sizes as are kept, and in a later frame one that is not made (no
    // cells at all): none of the three is deleted for it.
    store.begin_frame();
    assert!(store.avatar(url, (0, 1), false).is_none());
    assert!(store.cleanup_sequence(false).is_empty());
    for (&cells, &id) in sizes.iter().zip(&ids) {
        assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
    }
    assert!(store.cleanup_sequence(false).is_empty());
}

/// A room picture that failed stays failed, whatever time it is.
#[test]
fn a_failed_room_picture_is_not_tried_again() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://example.org/room";
    store.begin_frame();
    assert!(store.request_avatar(url).is_none());
    assert_eq!(store.take_avatar_requests().len(), 1);
    store.on_avatar(url, Err("could not be loaded".into()));
    store.avatars.items.get_mut(url).unwrap().state = SmallState::Failed {
        retry_at: Instant::now(),
    };
    store.begin_frame();
    assert!(store.request_avatar(url).is_none());
    assert!(store.take_avatar_requests().is_empty());
}

#[test]
fn request_avatar_fetches_pixels_even_without_kitty() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let url = "mxc://example.org/room-avatar";
    // First request queues a fetch and returns None immediately.
    assert!(store.request_avatar(url).is_none());
    assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);
    // A duplicate request while Loading does not enqueue a second fetch.
    assert!(store.request_avatar(url).is_none());
    assert!(store.take_avatar_requests().is_empty());
    // Once delivered, request_avatar returns the 96x96 pixels.
    store.on_avatar(url, Ok(decoded(96, 96)));
    assert_eq!(store.request_avatar(url).unwrap().width(), 96);
    assert_eq!(store.request_avatar(url).unwrap().height(), 96);
}

#[test]
fn terminal_avatar_path_keeps_original_pixel_format_and_empty_browser_index() {
    let rgb = image::RgbImage::from_pixel(32, 32, image::Rgb([12, 34, 56]));
    let rgb_decoded = || Decoded {
        pixels: Arc::new(DynamicImage::ImageRgb8(rgb.clone())),
        original: (32, 32),
        moves: false,
    };
    let url = "mxc://example.org/terminal-avatar";

    // Terminal kitty path: RGB8 stays RGB8 (no alpha added, no browser id map populated).
    let mut kitty_store = ImageStore::new(kitty());
    kitty_store.set_platform(Platform::Terminal);
    kitty_store.begin_frame();
    assert!(kitty_store.request_avatar(url).is_none());
    kitty_store.on_avatar(url, Ok(rgb_decoded()));
    let pixels = kitty_store
        .request_avatar(url)
        .expect("avatar cached on terminal");
    assert!(
        pixels.as_rgb8().is_some(),
        "terminal avatar must not be converted to RGBA8"
    );
    assert!(pixels.as_rgba8().is_none());
    assert!(kitty_store.avatars.files.is_empty());
    assert!(kitty_store.avatar_placements().is_empty());

    // Browser path: stores compressed bytes directly without RGBA decode or PNG re-encode,
    // and routes oversized (> 512×512) un-thumbnailed fallbacks through DownscaleAvatar.
    let mut web_store = ImageStore::new(Graphics::halfblocks());
    web_store.set_platform(Platform::Browser);
    web_store.begin_frame();
    assert!(!web_store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    web_store.on_avatar_bytes(url, vec![0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg", (96, 96));
    assert!(web_store.take_os_requests().is_empty());
    web_store.begin_frame();
    assert!(web_store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    let id = web_store.avatar_placements()[0].id;
    assert_ne!(id, 0);
    assert_eq!(web_store.avatars.files.len(), 1);
    assert!(web_store.has_avatar(id));
    assert_eq!(
        web_store.avatar_bytes(id),
        Some(([0xFFu8, 0xD8, 0xFF, 0xE0].as_slice(), "image/jpeg"))
    );

    // Oversized (> 512×512) fallback avatar requests async browser downscaling first.
    let big_url = "mxc://example.org/unthumbnailed-avatar";
    web_store.begin_frame();
    assert!(!web_store.place_avatar(
        big_url,
        Rect::new(2, 5, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    web_store.on_avatar_bytes(
        big_url,
        vec![0x89, b'P', b'N', b'G'],
        "image/png",
        (2048, 2048),
    );
    let reqs = web_store.take_os_requests();
    let [
        OsRequest::DownscaleAvatar {
            id: scale_id,
            original,
            crop: true,
            ..
        },
    ] = reqs.as_slice()
    else {
        panic!("expected DownscaleAvatar(crop=true), got {reqs:?}");
    };
    assert_eq!(*original, (2048, 2048));
    let scale_id = *scale_id;
    // Not placed until the browser returns the downscaled bytes.
    web_store.begin_frame();
    assert!(!web_store.place_avatar(
        big_url,
        Rect::new(2, 5, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    assert!(
        web_store
            .on_browser_avatar_scaled(scale_id, Ok((vec![0x89, b'P', b'N', b'G', 9], "image/png")))
    );
    web_store.begin_frame();
    assert!(web_store.place_avatar(
        big_url,
        Rect::new(2, 5, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    let scaled_av_id = web_store.avatar_placements()[0].id;
    assert_eq!(
        web_store.avatar_bytes(scaled_av_id),
        Some(([0x89u8, b'P', b'N', b'G', 9].as_slice(), "image/png"))
    );
}

#[test]
fn browser_avatar_reencodes_padded_and_animated_formats_to_stay_compact_and_still() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);

    // Compact static PNG <= 64 KiB stores directly without DownscaleAvatar.
    let mut static_png = Vec::new();
    static_png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    static_png.extend_from_slice(&13u32.to_be_bytes());
    static_png.extend_from_slice(b"IHDR");
    static_png.extend_from_slice(&[0u8; 13]);
    static_png.extend_from_slice(&[0u8; 4]);
    static_png.extend_from_slice(&0u32.to_be_bytes());
    static_png.extend_from_slice(b"IDAT");
    static_png.extend_from_slice(&[0u8; 4]);

    let static_url = "mxc://example.org/static-png";
    store.begin_frame();
    assert!(!store.place_avatar(
        static_url,
        Rect::new(2, 1, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    store.on_avatar_bytes(static_url, static_png, "image/png", (96, 96));
    assert!(
        store.take_os_requests().is_empty(),
        "compact static PNG should bypass DownscaleAvatar"
    );

    // Padded 1x1 PNG over AVATAR_REENCODE_BYTES routes to DownscaleAvatar (M3).
    let padded_url = "mxc://example.org/padded-1x1";
    store.begin_frame();
    let _ = store.place_avatar(
        padded_url,
        Rect::new(2, 2, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    );
    store.on_avatar_bytes(
        padded_url,
        vec![0u8; AVATAR_REENCODE_BYTES + 1],
        "image/png",
        (1, 1),
    );
    assert!(matches!(
        store.take_os_requests().as_slice(),
        [OsRequest::DownscaleAvatar { .. }]
    ));

    // GIF and WebP always route to DownscaleAvatar so animated avatars freeze to frame 0 (L5).
    for (url, mime) in [
        ("mxc://example.org/anim-gif", "image/gif"),
        ("mxc://example.org/anim-webp", "image/webp"),
    ] {
        store.begin_frame();
        let _ = store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::User, false);
        store.on_avatar_bytes(url, vec![1, 2, 3, 4], mime, (96, 96));
        assert!(
            matches!(
                store.take_os_requests().as_slice(),
                [OsRequest::DownscaleAvatar { .. }]
            ),
            "{mime} avatar must route through DownscaleAvatar to freeze animation"
        );
    }

    // APNG (PNG with acTL chunk before IDAT) also routes to DownscaleAvatar (L5).
    let mut apng = Vec::new();
    apng.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    apng.extend_from_slice(&13u32.to_be_bytes());
    apng.extend_from_slice(b"IHDR");
    apng.extend_from_slice(&[0u8; 13]);
    apng.extend_from_slice(&[0u8; 4]);
    apng.extend_from_slice(&8u32.to_be_bytes());
    apng.extend_from_slice(b"acTL");
    apng.extend_from_slice(&[0u8; 8]);
    apng.extend_from_slice(&[0u8; 4]);
    apng.extend_from_slice(&0u32.to_be_bytes());
    apng.extend_from_slice(b"IDAT");
    apng.extend_from_slice(&[0u8; 4]);

    let apng_url = "mxc://example.org/anim-apng";
    store.begin_frame();
    let _ = store.place_avatar(
        apng_url,
        Rect::new(2, 4, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    );
    store.on_avatar_bytes(apng_url, apng, "image/png", (96, 96));
    assert!(matches!(
        store.take_os_requests().as_slice(),
        [OsRequest::DownscaleAvatar { .. }]
    ));
}

#[test]
fn browser_avatar_cache_enforces_byte_budget_below_entry_cap() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);

    // 80 avatars × 60 KiB = 4.8 MiB > BROWSER_AVATAR_BYTES (4 MiB), while 80 < 128 entries.
    // Byte-based LRU eviction must trim the oldest unseen entries down to <= 4 MiB.
    let chunk_size = 60 * 1024;
    for n in 0..80 {
        store.begin_frame();
        let url = format!("mxc://example.org/byte-budget-{n}");
        let _ = store.place_avatar(&url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        store.on_avatar_bytes(&url, vec![0xFF; chunk_size], "image/jpeg", (96, 96));
    }
    let actual_bytes: usize = store.avatars.files.values().map(|a| a.bytes.len()).sum();
    assert_eq!(store.avatars.file_bytes, actual_bytes);
    assert!(
        actual_bytes <= BROWSER_AVATAR_BYTES,
        "retained avatar bytes ({actual_bytes}) exceeded {BROWSER_AVATAR_BYTES}"
    );
    assert!(
        store.avatars.files.len() < 80,
        "byte eviction should have dropped oldest avatars before hitting 128 entries"
    );

    // Clearing resets the running byte counter cleanly.
    store.clear();
    assert_eq!(store.avatars.file_bytes, 0);
    assert!(store.avatars.files.is_empty());
}

/// Discriminates `images N1` store-side cancellation: superseding an avatar rescale or
/// evicting a `Loading` avatar removes its old id from the jobs of the page so
/// `has_pending_avatar_rescale` returns `false` and the browser shell drops the queued job.
#[test]
fn superseded_or_evicted_loading_avatar_clears_pending_rescale_id() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);

    // 1. Supersede: same URL receives a second `DownscaleAvatar` after re-request ->
    //    only the newer id stays pending.
    let dup_url = "mxc://example.org/superseded";
    store.begin_frame();
    let _ = store.place_avatar(
        dup_url,
        Rect::new(2, 1, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    );
    store.on_avatar_bytes(dup_url, vec![0xAA; 128], "image/gif", (96, 96));
    let [OsRequest::DownscaleAvatar { id: first_id, .. }] = store.take_os_requests()[..] else {
        panic!("expected first DownscaleAvatar");
    };
    assert!(store.has_pending_avatar_rescale(first_id));

    // Second arrival for the same Loading avatar supersedes `first_id`.
    store.on_avatar_bytes(dup_url, vec![0xBB; 128], "image/gif", (96, 96));
    let [OsRequest::DownscaleAvatar { id: second_id, .. }] = store.take_os_requests()[..] else {
        panic!("expected second DownscaleAvatar");
    };
    assert!(!store.has_pending_avatar_rescale(first_id));
    assert!(store.has_pending_avatar_rescale(second_id));

    // 2. Eviction: filling past `BROWSER_AVATAR_ENTRIES` evicts the oldest Loading avatar
    //    and removes `second_id` from the jobs of the page.
    let cap = BROWSER_AVATAR_ENTRIES;
    for n in 0..=cap {
        store.begin_frame();
        let url = format!("mxc://example.org/fill-{n}");
        let _ = store.place_avatar(&url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        store.on_avatar_bytes(&url, vec![0xFF; 32], "image/png", (64, 64));
    }
    assert!(
        !store.has_pending_avatar_rescale(second_id),
        "evicting a Loading avatar must clear its pending rescale id"
    );
}

/// Discriminates `R3-2`: an avatar downscale job refused by queue overflow or timeout
/// (`AvatarScaleError::RetryLater`) stays retryable with exponential backoff instead of
/// becoming permanently `Failed` for the session, while a permanent decode failure
/// (`AvatarScaleError::Failed`) still stays `Failed`.
#[test]
fn avatar_downscale_overflow_and_timeout_stay_retryable_while_decode_error_fails() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);

    let url = "mxc://example.org/overflow-avatar";
    store.begin_frame();
    let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
    assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);

    store.on_avatar_bytes(url, vec![0xAA; 128], "image/gif", (96, 96));
    let [OsRequest::DownscaleAvatar { id: id1, .. }] = store.take_os_requests()[..] else {
        panic!("expected DownscaleAvatar");
    };
    assert!(store.on_browser_avatar_scaled(id1, Err(AvatarScaleError::RetryLater)));
    assert!(!store.has_pending_avatar_rescale(id1));

    // Immediately after overflow, backoff suppresses re-requesting.
    store.begin_frame();
    let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
    assert!(store.take_avatar_requests().is_empty());

    // Expire the retry deadline while the avatar stays off screen: `tick()` wakes
    // exactly ONCE (edge-triggered) so an off-screen avatar does not redraw 4x/s,
    // and the later placement still consumes the due retry and re-requests it.
    let first_wait = match store.avatars.items.get(url).unwrap().state {
        SmallState::RetryLater { retry_at: Some(at) } => {
            at.saturating_duration_since(Instant::now())
        }
        _ => panic!("expected SmallState::RetryLater with deadline"),
    };
    store.avatars.items.get_mut(url).unwrap().state = SmallState::RetryLater {
        retry_at: Some(Instant::now() - Duration::from_millis(1)),
    };
    assert!(
        store.tick(),
        "elapsed avatar RetryLater must request one redraw"
    );
    assert!(
        !store.tick(),
        "off-screen elapsed avatar RetryLater must not keep waking subsequent ticks"
    );
    store.begin_frame();
    let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
    assert_eq!(
        store.take_avatar_requests(),
        vec![url.to_owned()],
        "overflow avatar must be requested again after backoff"
    );

    // Second overflow backs off longer (`failures` preserved, ~2 s vs ~1 s), and
    // overflow retries remain uncapped even past `AVATAR_TIMEOUT_RETRIES_MAX`.
    store.on_avatar_bytes(url, vec![0xBB; 128], "image/gif", (96, 96));
    let [OsRequest::DownscaleAvatar { id: id2, .. }] = store.take_os_requests()[..] else {
        panic!("expected second DownscaleAvatar");
    };
    assert!(store.on_browser_avatar_scaled(id2, Err(AvatarScaleError::RetryLater)));
    let second_wait = match store.avatars.items.get(url).unwrap().state {
        SmallState::RetryLater { retry_at: Some(at) } => {
            at.saturating_duration_since(Instant::now())
        }
        _ => panic!("expected second SmallState::RetryLater with deadline"),
    };
    assert!(
        second_wait > first_wait,
        "consecutive RetryLater must double backoff ({first_wait:?} -> {second_wait:?})"
    );
    for _ in 0..5 {
        store.expire_avatar_retry_for_test(url);
        store.begin_frame();
        let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);
        store.on_avatar_bytes(url, vec![0xBB; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id, .. }] = store.take_os_requests()[..] else {
            panic!("expected DownscaleAvatar during overflow retries");
        };
        assert!(store.on_browser_avatar_scaled(id, Err(AvatarScaleError::RetryLater)));
        assert!(matches!(
            store.avatars.items[url].state,
            SmallState::RetryLater { .. }
        ));
    }

    // Decode timeouts (`AvatarScaleError::TimedOut`) retry up to
    // `AVATAR_TIMEOUT_RETRIES_MAX` attempts, then turn permanently `Failed` so a
    // hanging avatar cannot hold the single downscale slot forever.
    let hang_url = "mxc://example.org/hanging-avatar";
    for attempt in 1..=AVATAR_TIMEOUT_RETRIES_MAX {
        store.begin_frame();
        let _ = store.place_avatar(
            hang_url,
            Rect::new(2, 2, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        );
        assert_eq!(
            store.take_avatar_requests(),
            vec![hang_url.to_owned()],
            "attempt {attempt} should request hanging avatar"
        );
        store.on_avatar_bytes(hang_url, vec![0xDD; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id, .. }] = store.take_os_requests()[..] else {
            panic!("expected DownscaleAvatar on attempt {attempt}");
        };
        assert!(store.on_browser_avatar_scaled(id, Err(AvatarScaleError::TimedOut)));
        if attempt < AVATAR_TIMEOUT_RETRIES_MAX {
            assert!(matches!(
                store.avatars.items[hang_url].state,
                SmallState::RetryLater { retry_at: Some(_) }
            ));
            store.expire_avatar_retry_for_test(hang_url);
        } else {
            assert!(matches!(
                store.avatars.items[hang_url].state,
                SmallState::Failed { .. }
            ));
        }
    }
    // After reaching the timeout cap, the hanging avatar is never fetched again.
    store.begin_frame();
    let _ = store.place_avatar(
        hang_url,
        Rect::new(2, 2, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    );
    assert!(store.take_avatar_requests().is_empty());

    // Permanent decode failure (`AvatarScaleError::Failed`) still stays permanently Failed.
    let bad_url = "mxc://example.org/corrupt-avatar";
    store.begin_frame();
    let _ = store.place_avatar(
        bad_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    );
    let _ = store.take_avatar_requests();
    store.on_avatar_bytes(bad_url, vec![0xCC; 128], "image/gif", (96, 96));
    let [OsRequest::DownscaleAvatar { id: bad_id, .. }] = store.take_os_requests()[..] else {
        panic!("expected DownscaleAvatar for corrupt avatar");
    };
    assert!(store.on_browser_avatar_scaled(bad_id, Err(AvatarScaleError::Failed)));
    assert!(matches!(
        store.avatars.items[bad_url].state,
        SmallState::Failed { .. }
    ));
    store.avatars.items.get_mut(bad_url).unwrap().state = SmallState::Failed {
        retry_at: Instant::now() - Duration::from_secs(60),
    };
    store.begin_frame();
    let _ = store.place_avatar(
        bad_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    );
    assert!(store.take_avatar_requests().is_empty());
}

/// The page has room for 64 files of this size, and none of them needs scaling.
#[test]
fn a_room_picture_that_arrives_late_is_not_dropped_for_the_room_it_takes() {
    let file = || vec![0x42u8; AVATAR_REENCODE_BYTES];
    let place = |store: &mut ImageStore, url: &str| {
        store.place_avatar(url, Rect::new(0, 0, 2, 1), 0, 1, AvatarKind::Room, false)
    };
    let late = "mxc://example.org/late";
    for scaled in [false, true] {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.begin_frame();
        assert!(!place(&mut store, late));
        let job = scaled.then(|| {
            store.on_avatar_bytes(late, b"GIF89a".to_vec(), "image/gif", (64, 64));
            let requests = store.take_os_requests();
            let [OsRequest::DownscaleAvatar { id, .. }] = requests.as_slice() else {
                panic!("the page is asked to scale it: {requests:?}");
            };
            *id
        });
        // Scrolled on: others are drawn and arrive, as many as there is room for.
        for n in 0..BROWSER_AVATAR_BYTES / AVATAR_REENCODE_BYTES {
            store.begin_frame();
            let url = format!("mxc://example.org/{n}");
            assert!(!place(&mut store, &url));
            store.on_avatar_bytes(&url, file(), "image/png", (64, 64));
        }
        store.begin_frame();
        match job {
            Some(id) => assert!(store.on_browser_avatar_scaled(id, Ok((file(), "image/png")))),
            None => store.on_avatar_bytes(late, file(), "image/png", (64, 64)),
        }
        let _ = store.take_avatar_requests();
        assert!(place(&mut store, late), "scaled: {scaled}");
        // The one unseen for longest made room, and no other.
        assert!(place(&mut store, "mxc://example.org/1"));
        assert!(store.take_avatar_requests().is_empty());
        assert!(!place(&mut store, "mxc://example.org/0"));
        assert_eq!(store.take_avatar_requests(), ["mxc://example.org/0"]);
    }
}

/// Unlike a custom emoji's, whose address stands in a text and has a limit of its own.
#[test]
fn a_room_picture_with_a_long_address_is_asked_for() {
    let long = format!("mxc://example.org/{}", "a".repeat(300));
    assert!(!crate::matrix::is_valid_mxc(&long));
    let mut store = ImageStore::new(kitty());
    store.begin_frame();
    assert!(store.request_avatar(&long).is_none());
    assert_eq!(store.take_avatar_requests(), [long.as_str()]);
    store.request_emote(&long);
    assert!(store.take_emote_requests().is_empty());
}

fn placed(store: &mut ImageStore, url: &str) -> bool {
    store.place_avatar(url, Rect::new(0, 0, 2, 1), 0, 1, AvatarKind::Room, false)
}

/// The number of the one job that the page has been given.
fn only_job(store: &mut ImageStore) -> u64 {
    let requests = store.take_os_requests();
    let [OsRequest::DownscaleAvatar { id, .. }] = requests.as_slice() else {
        panic!("the page is asked to scale one: {requests:?}");
    };
    *id
}

/// More than are kept, as all of them were on screen at once, and none is any more. `late` was
/// the first to go.
fn over_full(late: &str) -> ImageStore {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    let others: Vec<_> = (0..BROWSER_AVATAR_ENTRIES + 10)
        .map(|n| format!("mxc://example.org/{n}"))
        .collect();
    store.begin_frame();
    for url in others.iter().map(String::as_str).chain([late]) {
        assert!(!placed(&mut store, url));
    }
    store.begin_frame();
    for url in &others {
        assert!(!placed(&mut store, url));
    }
    store.begin_frame();
    assert_eq!(store.take_avatar_requests().len(), others.len() + 1);
    assert_eq!(store.avatars.items.len(), others.len() + 1);
    store
}

#[test]
fn no_room_is_made_for_a_room_picture_before_it_is_there() {
    let late = "mxc://example.org/late";
    let mut store = over_full(late);
    let all = store.avatars.items.len();
    store.on_avatar_bytes(late, b"GIF89a".to_vec(), "image/gif", (64, 64));
    let job = only_job(&mut store);
    assert!(store.has_pending_avatar_rescale(job));
    assert_eq!(store.avatars.items.len(), all);
    // An answer that nobody waits for brings nothing either.
    assert!(!store.on_browser_avatar_scaled(job + 1, Ok((vec![1; 8], "image/png"))));
    assert_eq!(store.avatars.items.len(), all);

    assert!(store.on_browser_avatar_scaled(job, Ok((vec![1; 8], "image/png"))));
    assert_eq!(store.avatars.items.len(), BROWSER_AVATAR_ENTRIES);
    assert!(placed(&mut store, late));
    assert!(store.take_avatar_requests().is_empty());
}

/// The one that failed would be the first to go, and with it that it did.
#[test]
fn a_room_picture_that_fails_late_is_not_asked_for_again() {
    let late = "mxc://example.org/late";
    let empty = |store: &mut ImageStore| {
        store.on_avatar_bytes(late, Vec::new(), "image/png", (64, 64));
    };
    let not_fetched = |store: &mut ImageStore| store.on_avatar(late, Err("gone".to_owned()));
    let not_scaled = |store: &mut ImageStore| {
        store.on_avatar_bytes(late, b"GIF89a".to_vec(), "image/gif", (64, 64));
        let job = only_job(store);
        store.begin_frame();
        assert!(store.on_browser_avatar_scaled(job, Err(AvatarScaleError::Failed)));
    };
    let failures: [&dyn Fn(&mut ImageStore); 3] = [&empty, &not_fetched, &not_scaled];
    for (n, fail) in failures.iter().enumerate() {
        let mut store = over_full(late);
        fail(&mut store);
        assert!(!placed(&mut store, late), "{n}");
        assert!(store.take_avatar_requests().is_empty(), "{n}");
    }
}

/// Asked for long ago, and its file came just now: others have been unseen for longer.
#[test]
fn a_room_picture_that_the_page_scales_does_not_make_room_for_the_next_one() {
    let late = "mxc://example.org/late";
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.begin_frame();
    assert!(!placed(&mut store, late));
    for n in 1..BROWSER_AVATAR_ENTRIES {
        store.begin_frame();
        assert!(!placed(&mut store, &format!("mxc://example.org/{n}")));
    }
    store.on_avatar_bytes(late, b"GIF89a".to_vec(), "image/gif", (64, 64));
    let job = only_job(&mut store);
    store.begin_frame();
    assert!(!placed(&mut store, "mxc://example.org/new"));
    assert!(!store.avatars.items.contains_key("mxc://example.org/1"));
    assert!(store.has_pending_avatar_rescale(job));
    assert!(store.on_browser_avatar_scaled(job, Ok((vec![1; 8], "image/png"))));
    let _ = store.take_avatar_requests();
    assert!(placed(&mut store, late));
    assert!(store.take_avatar_requests().is_empty());
}
