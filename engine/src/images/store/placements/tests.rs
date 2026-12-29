use super::{
    AvatarKind, BrowserAvatarGuard, PictureKind, PicturePlacement, SavedAvatarCell,
    browser_avatar_retry_wait,
};
use crate::app::OsRequest;
use crate::images::store::avatars::BROWSER_AVATAR_ENTRIES;
use crate::images::store::{BROWSER_CACHE_BYTES, Entry, ImageStore};
use crate::images::testing::remote_image;
use crate::images::{BROWSER_THUMBNAIL_PIXELS, Graphics};
use crate::platform::Platform;
use crate::time::Instant;
use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use std::time::Duration;

#[test]
fn browser_avatars_queue_place_cover_evict_and_redact_debug() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    // Terminal halfblocks never records browser avatar placements.
    assert!(!store.browser_avatars());
    store.begin_frame();
    assert!(!store.place_avatar(
        "mxc://example.org/secret-room-avatar",
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    assert!(store.avatar_placements().is_empty());
    assert!(store.take_avatar_requests().is_empty());

    // Switching to Platform::Browser enables browser avatar placements.
    store.set_platform(Platform::Browser);
    assert!(store.browser_avatars());

    let room_url = "mxc://example.org/secret-room-avatar";
    let user_url = "mxc://example.org/secret-user-avatar";
    let broken_url = "mxc://example.org/broken-avatar";

    // First frame queues fetches and leaves tiles underneath (no placement yet).
    store.begin_frame();
    assert!(!store.place_avatar(
        room_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    assert!(!store.place_avatar(
        user_url,
        Rect::new(2, 5, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    assert!(!store.place_avatar(
        broken_url,
        Rect::new(2, 7, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    assert!(store.avatar_placements().is_empty());
    assert_eq!(
        store.take_avatar_requests(),
        vec![
            room_url.to_owned(),
            user_url.to_owned(),
            broken_url.to_owned()
        ]
    );

    // Deliver two header-verified compressed avatars and one failure.
    let room_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
    let user_bytes = vec![0x89, b'P', b'N', b'G', 4, 5, 6];
    store.on_avatar_bytes(room_url, room_bytes.clone(), "image/jpeg", (96, 96));
    store.on_avatar_bytes(user_url, user_bytes.clone(), "image/png", (64, 64));
    store.on_avatar(broken_url, Err("not found".into()));

    // Next frame places the two ready avatars, never the failed one.
    store.begin_frame();
    assert!(store.place_avatar(
        room_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    assert!(store.place_avatar(
        user_url,
        Rect::new(2, 5, 2, 1),
        0,
        1,
        AvatarKind::User,
        false,
    ));
    assert!(!store.place_avatar(
        broken_url,
        Rect::new(2, 7, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    assert_eq!(store.avatar_placements().len(), 2);
    let p_room = store.avatar_placements()[0];
    let p_user = store.avatar_placements()[1];
    assert_eq!(p_room.rect(), Rect::new(2, 3, 2, 1));
    assert_eq!(p_room.kind, AvatarKind::Room);
    assert_eq!(p_room.skip, 0);
    assert_eq!(p_room.total_rows, 1);
    assert_eq!(p_user.rect(), Rect::new(2, 5, 2, 1));
    assert_eq!(p_user.kind, AvatarKind::User);
    assert_ne!(p_room.id, p_user.id);

    assert!(store.has_avatar(p_room.id));
    assert!(store.has_avatar(p_user.id));
    assert_eq!(
        store.avatar_bytes(p_room.id),
        Some((room_bytes.as_slice(), "image/jpeg"))
    );
    assert_eq!(
        store.avatar_bytes(p_user.id),
        Some((user_bytes.as_slice(), "image/png"))
    );

    // Privacy: Debug of both store and placements never reveals mxc:// URLs.
    let debug_text = format!("{store:?} {:?}", store.avatar_placements());
    assert!(!debug_text.contains("mxc://"), "{debug_text}");
    assert!(!debug_text.contains("secret-"), "{debug_text}");

    // Covered frame suppresses placement while keeping entries cached.
    store.begin_frame();
    assert!(!store.place_avatar(
        room_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        true,
    ));
    assert!(store.avatar_placements().is_empty());
    assert!(store.has_avatar(p_room.id));
    assert!(store.avatar_bytes(p_room.id).is_some());

    // Verifying against a cutout drops wholly covered placements while keeping uncovered ones.
    let guard_for = |rect: Rect| BrowserAvatarGuard {
        cells: rect
            .positions()
            .map(|pos| SavedAvatarCell {
                x: pos.x,
                y: pos.y,
                saved: Cell::default(),
                expected_fg: Color::Reset,
                expected_bg: Color::Reset,
                expected_modifier: Modifier::empty(),
            })
            .collect(),
    };
    store.begin_frame();
    let room_rect = Rect::new(2, 3, 2, 1);
    assert!(store.place_avatar(room_url, room_rect, 0, 1, AvatarKind::Room, false));
    store.set_last_avatar_guard(guard_for(room_rect));
    let user_rect = Rect::new(2, 5, 2, 1);
    assert!(store.place_avatar(user_url, user_rect, 0, 1, AvatarKind::User, false));
    store.set_last_avatar_guard(guard_for(user_rect));
    let cutout = Rect::new(0, 2, 10, 2);
    let _ =
        store.verify_browser_avatars(|_, _, _, _, _| true, |x, y| cutout.contains((x, y).into()));
    assert_eq!(store.avatar_placements(), &[p_user]);

    // Eviction uses the tighter 128-entry browser cap and drops old entries from
    // `avatar_bytes_by_id`; re-fetching yields a strictly newer id.
    let evicted_id = p_room.id;
    for n in 0..BROWSER_AVATAR_ENTRIES + 10 {
        store.begin_frame();
        let filler = format!("mxc://example.org/filler-{n}");
        let _ = store.place_avatar(
            &filler,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        );
        store.on_avatar_bytes(&filler, vec![0x89, b'P', b'N', b'G'], "image/png", (32, 32));
    }
    assert!(!store.has_avatar(evicted_id));
    assert!(store.avatar_bytes(evicted_id).is_none());
    assert!(store.avatar_bytes_by_id.len() <= BROWSER_AVATAR_ENTRIES);

    // Re-fetching the evicted URL allocates a strictly newer id.
    store.begin_frame();
    assert!(!store.place_avatar(
        room_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    store.on_avatar_bytes(room_url, room_bytes.clone(), "image/jpeg", (96, 96));
    store.begin_frame();
    assert!(store.place_avatar(
        room_url,
        Rect::new(2, 3, 2, 1),
        0,
        1,
        AvatarKind::Room,
        false,
    ));
    let new_id = store.avatar_placements()[0].id;
    assert!(new_id > evicted_id);
    assert!(store.has_avatar(new_id));
    assert_eq!(
        store.avatar_bytes(new_id),
        Some((room_bytes.as_slice(), "image/jpeg"))
    );

    // Disabling browser avatars clears active placements immediately.
    store.set_browser_avatars(false);
    assert!(!store.browser_avatars());
    assert!(store.avatar_placements().is_empty());
    store.set_browser_avatars(true);
    assert!(store.browser_avatars());

    // `clear()` (logout) wipes placements and cached byte handles.
    store.clear();
    assert!(store.avatar_placements().is_empty());
    assert!(!store.has_avatar(new_id));
    assert!(store.avatar_bytes(new_id).is_none());
}

#[test]
fn browser_avatar_canvas_failure_backs_off_exponentially_and_resets_on_success() {
    assert_eq!(browser_avatar_retry_wait(1), Duration::from_secs(1));
    assert_eq!(browser_avatar_retry_wait(2), Duration::from_secs(2));
    assert_eq!(browser_avatar_retry_wait(3), Duration::from_secs(4));
    assert_eq!(browser_avatar_retry_wait(4), Duration::from_secs(8));
    assert_eq!(browser_avatar_retry_wait(5), Duration::from_secs(16));
    assert_eq!(browser_avatar_retry_wait(6), Duration::from_secs(32));
    assert_eq!(browser_avatar_retry_wait(7), Duration::from_secs(60));
    assert_eq!(browser_avatar_retry_wait(10), Duration::from_secs(60));

    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    let url = "mxc://example.org/flaky-canvas";

    store.begin_frame();
    assert!(!store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    store.on_avatar_bytes(url, vec![0x89, b'P', b'N', b'G'], "image/png", (64, 64));

    // First draw places it.
    store.begin_frame();
    assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    let id = store.avatar_placements()[0].id;

    // 1st failure: dropped immediately, backs off 1 s.
    let wait1 = store.record_avatar_failure_at(id, Instant::now());
    assert_eq!(wait1, Duration::from_secs(1));
    assert!(store.avatar_placements().is_empty());

    // Next frame during cooldown refuses placement so the initial tile stays visible.
    store.begin_frame();
    assert!(!store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    assert!(store.avatar_placements().is_empty());
    assert!(!store.tick());

    // Cooldown elapses: tick clears `retry_at` (keeping failure count) and asks for a redraw.
    store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick());
    // A second tick before another failure does not re-trigger.
    assert!(!store.tick());

    // Retry places again; if it fails a 2nd and 3rd time, backoff doubles 2 s -> 4 s.
    store.begin_frame();
    assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    assert_eq!(
        store.record_avatar_failure_at(id, Instant::now()),
        Duration::from_secs(2)
    );
    store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick());
    store.begin_frame();
    assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    assert_eq!(
        store.record_avatar_failure_at(id, Instant::now()),
        Duration::from_secs(4)
    );

    // Once a retry succeeds, failure history resets so a later failure starts back at 1 s.
    store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick());
    store.begin_frame();
    assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
    store.on_browser_avatar_succeeded(id);
    assert!(store.avatar_retries.is_empty());
    assert_eq!(
        store.record_avatar_failure_at(id, Instant::now()),
        Duration::from_secs(1)
    );
}

#[test]
fn browser_real_pictures_zero_rgba_16mb_lru_viewer_close_and_cooldown_fallback() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.set_browser_metrics(9.0, 18.0, 3.0, (390.0, 844.0));
    assert!(store.browser_pictures());

    // 1. Inline decode with real pictures enabled emits ZERO SampleBitmapRgba.
    let info = remote_image("mxc://example.org/real-inline", Some((1280, 720)));
    store.begin_frame();
    store.request(&info);
    let reqs = store.take_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].max_pixels, Some((1080, 648)));
    store.on_image_bytes(
        &info.key,
        false,
        vec![1, 2],
        "image/jpeg",
        (1280, 720),
        (1080, 607),
        false,
        false,
    );
    let os_reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: pic_id, .. }] = os_reqs.as_slice() else {
        panic!("expected DecodeImage");
    };
    let pic_id = *pic_id;
    assert!(store.on_browser_image_decoded(pic_id, Ok((1080, 607))));
    assert!(
        store.take_os_requests().is_empty(),
        "real picture decode must NOT request SampleBitmapRgba"
    );
    assert!(!store.is_loading(&info.key));
    assert_eq!(store.picture_bitmap_size(pic_id), Some((1080, 607)));

    // Drawing places a PicturePlacement with zero SampleBitmapRgba.
    store.begin_frame();
    assert!(store.place_inline_picture(&info.key, Rect::new(26, 2, 40, 12), 0, 12, true, false));
    assert_eq!(
        store.picture_placements(),
        &[PicturePlacement {
            id: pic_id,
            anim_id: None,
            x: 26,
            y: 2,
            width: 40,
            height: 12,
            skip: 0,
            total_rows: 12,
            kind: PictureKind::Inline { play_mark: true },
            plays: false,
            gif_badge: false,
        }]
    );
    assert!(store.take_os_requests().is_empty());

    // 2. Canvas creation failure enters 1s -> 2s cooldown and triggers SampleBitmapRgba fallback.
    assert_eq!(
        store.record_picture_failure_at(pic_id, Instant::now()),
        Duration::from_secs(1)
    );
    assert!(store.picture_placements().is_empty());
    store.begin_frame();
    assert!(!store.place_inline_picture(&info.key, Rect::new(26, 2, 40, 12), 0, 12, true, false));
    assert!(store.inline(&info.key, (40, 12), false).is_none());
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::SampleBitmapRgba {
            id: pic_id,
            max: BROWSER_THUMBNAIL_PIXELS,
        }]
    );
    // Simulate cooldown elapsed -> retry places again; second failure doubles to 2s;
    // success resets retry state.
    store.picture_retries.get_mut(&pic_id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick());
    store.begin_frame();
    assert!(store.place_inline_picture(&info.key, Rect::new(26, 2, 40, 12), 0, 12, true, false));
    assert_eq!(
        store.record_picture_failure_at(pic_id, Instant::now()),
        Duration::from_secs(2)
    );
    store.picture_retries.get_mut(&pic_id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick());
    store.begin_frame();
    assert!(store.place_inline_picture(&info.key, Rect::new(26, 2, 40, 12), 0, 12, true, false));
    store.on_browser_picture_succeeded(pic_id);
    assert!(store.picture_retries.is_empty());

    // 3. 16 MiB inline bitmap pixel LRU budget evicts oldest unused bitmaps.
    // Each 1024x1024 bitmap is 4 MiB -> 5 bitmaps = 20 MiB > 16 MiB, so oldest evicts.
    let mut lru_ids = Vec::new();
    let mut lru_released = Vec::new();
    for n in 0..5 {
        store.begin_frame();
        let k = format!("mxc://example.org/lru-{n}");
        let img = remote_image(&k, Some((1024, 1024)));
        store.request(&img);
        let _ = store.take_requests();
        store.on_image_bytes(
            &k,
            false,
            vec![1],
            "image/png",
            (1024, 1024),
            (1024, 1024),
            false,
            false,
        );
        let mut id = None;
        for req in store.take_os_requests() {
            match req {
                OsRequest::DecodeImage { id: d, .. } => id = Some(d),
                OsRequest::ReleaseImages(ids) => lru_released.extend(ids),
                _ => {}
            }
        }
        let id = id.unwrap();
        lru_ids.push(id);
        assert!(store.on_browser_image_decoded(id, Ok((1024, 1024))));
        for req in store.take_os_requests() {
            if let OsRequest::ReleaseImages(ids) = req {
                lru_released.extend(ids);
            }
        }
    }
    // `info.key` (1080x607 ~ 2.6 MiB) + 4x4 MiB = 18.6 MiB -> `info.key` and `lru_ids[0]` evicted.
    assert!(lru_released.contains(&pic_id), "{lru_released:?}");
    assert!(lru_released.contains(&lru_ids[0]), "{lru_released:?}");
    let total_bytes: usize = store.entries.values().map(Entry::bytes).sum();
    assert!(total_bytes <= BROWSER_CACHE_BYTES, "{total_bytes}");

    // 4. Viewer bitmap emits zero SampleBitmapRgba and releases immediately on close_viewer.
    let v_info = remote_image("mxc://example.org/real-viewer", Some((2000, 1500)));
    store.open_viewer(&v_info);
    let v_reqs = store.take_requests();
    assert_eq!(v_reqs[0].max_pixels, Some((1170, 2048)));
    store.on_image_bytes(
        &v_info.key,
        true,
        vec![3, 4],
        "image/jpeg",
        (2000, 1500),
        (1170, 877),
        false,
        false,
    );
    let os_reqs = store.take_os_requests();
    let [OsRequest::DecodeImage { id: vid, .. }] = os_reqs.as_slice() else {
        panic!("expected viewer DecodeImage");
    };
    let vid = *vid;
    assert!(store.on_browser_image_decoded(vid, Ok((1170, 877))));
    assert!(store.take_os_requests().is_empty());
    store.begin_frame();
    assert!(store.place_viewer_picture(Rect::new(5, 2, 30, 20), false));
    assert_eq!(store.picture_placements().len(), 1);
    assert_eq!(store.picture_placements()[0].kind, PictureKind::Viewer);
    store.close_viewer();
    assert_eq!(
        store.take_os_requests(),
        vec![OsRequest::ReleaseImages(vec![vid])]
    );
}
