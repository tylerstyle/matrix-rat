use super::*;
use crate::images::BROWSER_FULL_PIXELS;
use crate::images::EMOTE_CELLS;
use crate::images::decode_avatar;
use crate::images::testing::*;
use std::io::Cursor;

#[test]
fn a_sticker_gets_less_room_than_a_photo() {
    let store = ImageStore::new(Graphics::halfblocks());
    let mut sticker = remote_image("mxc://x/sticker", Some((512, 512)));
    let photo = sticker.clone();
    sticker.sticker = true;
    assert_eq!(store.slot(&photo, 80), Slot::Cells(24, 12));
    assert_eq!(store.slot(&sticker, 80), Slot::Cells(14, 7));
    // A small one is not blown up.
    sticker.dimensions = Some((64, 64));
    assert_eq!(store.slot(&sticker, 80), Slot::Cells(7, 4));
    // One that does not say its size: the box of a sticker, not of a photo.
    sticker.dimensions = None;
    assert_eq!(store.slot(&sticker, 80), Slot::Cells(18, 7));
    // A narrow pane bounds it like every picture.
    assert_eq!(store.slot(&sticker, 10), Slot::Cells(10, 3));
    // One that claims an absurd shape still takes at least one cell and at most
    // the box.
    sticker.dimensions = Some((100_000, 1));
    assert_eq!(store.slot(&sticker, 80), Slot::Cells(18, 1));
    sticker.dimensions = Some((1, 100_000));
    assert_eq!(store.slot(&sticker, 80), Slot::Cells(1, 7));
}

#[test]
fn room_pictures_are_cut_to_fill_their_cells() {
    // The part of the picture with the shape of the cells, as large as possible.
    assert_eq!(cover_crop((96, 96), (20, 20)), (96, 96));
    assert_eq!(cover_crop((96, 96), (16, 20)), (76, 96));
    assert_eq!(cover_crop((96, 96), (24, 20)), (96, 80));
    assert_eq!(cover_crop((200, 50), (20, 20)), (50, 50));
    assert_eq!(cover_crop((0, 0), (0, 0)), (1, 1));

    // Any shape of file becomes a square of the kept size, cut from the middle.
    let mut wide = Vec::new();
    crate::images::demo_picture(400, 100)
        .write_to(&mut Cursor::new(&mut wide), image::ImageFormat::Png)
        .unwrap();
    let avatar = decode_avatar(&wide).unwrap();
    assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (96, 96));
    assert_eq!(avatar.original, (400, 100));
    // A small one is not blown up.
    let mut small = Vec::new();
    crate::images::demo_picture(30, 40)
        .write_to(&mut Cursor::new(&mut small), image::ImageFormat::Png)
        .unwrap();
    let avatar = decode_avatar(&small).unwrap();
    assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (30, 30));
    assert!(decode_avatar(b"junk").is_err());

    // Encoded for two cells at this font: 2x10 by 20 pixels.
    let encoded = encode_avatar(&avatar.pixels, kitty(), 7, (2, 1)).unwrap();
    assert_eq!(encoded.size, (2, 1));
    assert!(encode_avatar(&avatar.pixels, Graphics::halfblocks(), 7, (2, 1)).is_none());
}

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
    assert_eq!(store.avatars.len(), AVATAR_ENTRIES);
    // The oldest are gone, their copies in the terminal are freed, and the
    // pictures in messages are not touched by any of it.
    assert!(!store.avatars.contains_key("mxc://x/0"));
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

#[test]
fn remembered_sizes_are_bounded() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let kept = remote_image("mxc://x/kept", None);
    store.begin_frame();
    store.request(&kept);
    store.on_loaded(&kept.key, false, Ok(decoded(20, 10)));
    for n in 0..LEARNED_ENTRIES + 10 {
        store.learn(&format!("mxc://x/{n}"), (1, 1));
    }
    assert!(store.learned.len() <= LEARNED_ENTRIES);
    // What is still in the cache keeps its size.
    assert_eq!(store.learned.get(&kept.key), Some(&(20, 10)));
}

#[test]
fn a_dragged_window_starts_one_viewer_encoding_at_a_time() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    store.set_encoder(sender);
    let image = remote_image("mxc://x/a", Some((2000, 1000)));
    store.open_viewer(&image);
    store.on_loaded(&image.key, true, Ok(decoded(400, 200)));
    // Many sizes in a row while the first encoding is still running.
    for cols in 20..40 {
        assert!(matches!(
            store.viewer_content((cols, 10), false),
            ViewerContent::Preparing
        ));
    }
    let first = receiver.blocking_recv().unwrap();
    assert!(matches!(&first, EncodeDone::Viewer { size: (20, 10), .. }));
    // Nothing else was started.
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(receiver.try_recv().is_err());
    store.on_encoded(first);
    // The window ended up at another size: now that one is made.
    assert!(matches!(
        store.viewer_content((39, 10), false),
        ViewerContent::Preparing
    ));
    let second = receiver.blocking_recv().unwrap();
    assert!(matches!(&second, EncodeDone::Viewer { size: (39, 10), .. }));
    store.on_encoded(second);
    assert!(matches!(
        store.viewer_content((39, 10), false),
        ViewerContent::Ready(_)
    ));

    // One that was under way when the terminal forgot its pictures is not used.
    assert!(matches!(
        store.viewer_content((30, 10), false),
        ViewerContent::Preparing
    ));
    store.forget_encoded();
    store.on_encoded(receiver.blocking_recv().unwrap());
    assert!(matches!(
        store.viewer_content((30, 10), false),
        ViewerContent::Preparing
    ));
    store.on_encoded(receiver.blocking_recv().unwrap());
    assert!(matches!(
        store.viewer_content((30, 10), false),
        ViewerContent::Ready(_)
    ));
}

/// When synchronous encoding fails (for example, pictures turned off or a zero-sized
/// area without a background thread), the viewer reports failure instead of staying
/// stuck on "Preparing the picture…".
#[test]
fn viewer_reports_failure_when_synchronous_encoding_cannot_produce_a_picture() {
    let mut store = ImageStore::new(Graphics::off());
    let image = remote_image("mxc://x/a", Some((2000, 1000)));
    store.open_viewer(&image);
    assert!(matches!(
        store.viewer_content((20, 10), false),
        ViewerContent::Loading
    ));
    store.on_loaded(&image.key, true, Ok(decoded(400, 200)));
    assert_eq!(store.viewer_pixels(), Some((400, 200)));
    for _ in 0..2 {
        assert!(matches!(
            store.viewer_content((20, 10), false),
            ViewerContent::Failed("could not be prepared")
        ));
    }
    assert_eq!(store.viewer_pixels(), None);
}

/// With a per-frame encode budget (used on the browser's single thread), only a
/// bounded number of inline pictures encode per frame; the rest request another frame
/// and fill in progressively while already-cached pictures reuse their cells for free.
#[test]
fn encode_budget_bounds_work_per_frame_and_reuses_cached_cells() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_encode_budget(Some(2));
    let images: Vec<ImageInfo> = (0..5)
        .map(|n| remote_image(&format!("mxc://x/p{n}"), Some((160, 120))))
        .collect();
    store.begin_frame();
    for img in &images {
        store.request(img);
        store.on_loaded(&img.key, false, Ok(decoded(160, 120)));
    }

    // Frame 1: encodes p0 and p1; p2..p4 wait and request another frame.
    store.begin_frame();
    let ready: Vec<bool> = images
        .iter()
        .map(|img| store.inline(&img.key, (16, 6), false).is_some())
        .collect();
    assert_eq!(ready, [true, true, false, false, false]);
    assert!(store.take_redraw());

    // Frame 2: p0 and p1 hit the cache without spending budget; p2 and p3 encode; p4 waits.
    store.begin_frame();
    let ready: Vec<bool> = images
        .iter()
        .map(|img| store.inline(&img.key, (16, 6), false).is_some())
        .collect();
    assert_eq!(ready, [true, true, true, true, false]);
    assert!(store.take_redraw());

    // Frame 3: p4 finishes encoding; no further redraw needed.
    store.begin_frame();
    let ready: Vec<bool> = images
        .iter()
        .map(|img| store.inline(&img.key, (16, 6), false).is_some())
        .collect();
    assert_eq!(ready, [true, true, true, true, true]);
    assert!(!store.take_redraw());

    // Frame 4: all 5 hit cache; zero encodings performed.
    store.begin_frame();
    for img in &images {
        assert!(store.inline(&img.key, (16, 6), false).is_some());
    }
    assert_eq!(store.encoded_this_frame, 0);
    assert!(!store.take_redraw());

    // Clearing drops cached encodings along with entries.
    store.clear();
    assert!(store.entries.is_empty());
}

#[test]
fn layout_follows_what_is_known_about_a_picture() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let sized = remote_image("mxc://x/sized", Some((800, 600)));
    let unsized_ = remote_image("mxc://x/unsized", None);
    assert_eq!(store.slot(&sized, 80), Slot::Cells(32, 12));
    assert_eq!(store.slot(&unsized_, 80), Slot::Cells(24, 8));
    assert_eq!(store.slot(&unsized_, 10), Slot::Cells(10, 3));

    // The size is learned when the picture arrives, and stays known.
    let before = store.layout_rev;
    store.begin_frame();
    store.request(&unsized_);
    store.on_loaded(&unsized_.key, false, Ok(decoded(200, 100)));
    assert!(store.layout_rev > before);
    assert_eq!(store.slot(&unsized_, 80), Slot::Cells(20, 5));

    // A failure takes one line.
    store.request(&sized);
    store.on_loaded(&sized.key, false, Err("too large (34 MB)".into()));
    assert_eq!(
        store.slot(&sized, 80),
        Slot::Failed("too large (34 MB)".into())
    );
    assert_eq!(store.failure(&sized.key), Some("too large (34 MB)"));

    // Off: no space is kept at all.
    let off = ImageStore::new(Graphics::off());
    assert_eq!(off.slot(&sized, 80), Slot::Off);
}

#[test]
fn requests_are_made_once_and_results_nobody_waits_for_are_dropped() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let image = remote_image("mxc://x/a", Some((100, 100)));
    store.begin_frame();
    store.request(&image);
    store.request(&image);
    store.begin_frame();
    store.request(&image);
    let requests = store.take_requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].full);
    assert!(store.is_loading(&image.key));
    assert!(store.inline(&image.key, (10, 5), false).is_none());

    store.on_loaded(&image.key, false, Ok(decoded(100, 100)));
    assert!(!store.is_loading(&image.key));
    assert!(store.inline(&image.key, (10, 5), false).is_some());
    // Still there: no second request.
    store.request(&image);
    assert!(store.take_requests().is_empty());

    // A result for something never asked for is ignored.
    store.on_loaded("mxc://x/other", false, Ok(decoded(10, 10)));
    assert!(store.inline("mxc://x/other", (10, 5), false).is_none());

    // With pictures off nothing is requested.
    let mut off = ImageStore::new(Graphics::off());
    off.request(&image);
    assert!(off.take_requests().is_empty());
}

#[test]
fn the_cache_drops_what_was_unused_for_longest() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    // 640x480 RGBA is about 1.2 MB, so 64 MB hold a bit over fifty of them.
    let images: Vec<ImageInfo> = (0..80)
        .map(|n| remote_image(&format!("mxc://x/{n}"), Some((640, 480))))
        .collect();
    for image in &images {
        store.begin_frame();
        store.request(image);
        store.on_loaded(&image.key, false, Ok(decoded(640, 480)));
    }
    let bytes: usize = store.entries.values().map(Entry::bytes).sum();
    assert!(bytes <= CACHE_BYTES, "{bytes}");
    assert!(store.entries.len() < images.len());
    // The newest are kept, the oldest are gone and would be asked for again.
    assert!(store.inline(&images[79].key, (10, 5), false).is_some());
    assert!(!store.entries.contains_key(&images[0].key));
    store.take_requests();
    store.begin_frame();
    store.request(&images[0]);
    assert_eq!(store.take_requests().len(), 1);
    // Its size is still known, so the layout does not change while it reloads.
    assert_eq!(store.learned.get(&images[0].key), Some(&(640, 480)));
}

#[test]
fn kitty_pictures_are_deleted_from_the_terminal_when_dropped() {
    let mut store = ImageStore::new(kitty());
    let image = remote_image("mxc://x/a", Some((100, 100)));
    store.begin_frame();
    store.request(&image);
    store.on_loaded(&image.key, false, Ok(decoded(100, 100)));
    assert!(store.cleanup_sequence(false).is_empty());

    let first = store.inline(&image.key, (10, 5), false).unwrap().kitty_id;
    assert!(first.is_some());
    // Another size: the old encoding is of no use any more.
    let second = store.inline(&image.key, (8, 4), false).unwrap().kitty_id;
    assert_ne!(first, second);
    let sequence = store.cleanup_sequence(false);
    assert_eq!(
        sequence,
        format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", first.unwrap())
    );
    // Quitting deletes the rest.
    let sequence = store.cleanup_sequence(true);
    assert!(sequence.contains(&format!("i={},", second.unwrap())));
    assert!(store.cleanup_sequence(true).is_empty());

    // Half blocks leave nothing in the terminal.
    let mut plain = ImageStore::new(Graphics::halfblocks());
    plain.begin_frame();
    plain.request(&image);
    plain.on_loaded(&image.key, false, Ok(decoded(100, 100)));
    plain.inline(&image.key, (10, 5), false).unwrap();
    assert!(plain.cleanup_sequence(true).is_empty());
}

#[test]
fn a_transmission_that_was_painted_over_is_made_again() {
    let mut store = ImageStore::new(kitty());
    let image = remote_image("mxc://x/a", Some((100, 100)));
    store.begin_frame();
    store.request(&image);
    store.on_loaded(&image.key, false, Ok(decoded(100, 100)));

    // While something may cover it, nothing new is transmitted.
    assert!(store.inline(&image.key, (10, 5), true).is_none());

    let encoded = store.inline(&image.key, (10, 5), false).unwrap();
    assert!(!encoded.shown);
    let id = encoded.kitty_id;
    store.sent_inline(&image.key, 3, 4);
    // The cell was overwritten: the encoding is thrown away and redone.
    store.verify(|_, _| false);
    let encoded = store.inline(&image.key, (10, 5), false).unwrap();
    assert_ne!(encoded.kitty_id, id);
    store.sent_inline(&image.key, 3, 4);
    store.verify(|x, y| (x, y) == (3, 4));
    // Now it is with the terminal, and a popup on top is no problem any more.
    let encoded = store.inline(&image.key, (10, 5), true).unwrap();
    assert!(encoded.shown);
}

#[test]
fn viewer_loads_the_whole_file_and_rescues_a_failed_thumbnail() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let image = remote_image("mxc://x/a", Some((2000, 1000)));
    store.begin_frame();
    store.request(&image);
    store.on_loaded(&image.key, false, Err("could not be loaded".into()));
    store.take_requests();

    store.open_viewer(&image);
    let requests = store.take_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].full);
    assert!(matches!(
        store.viewer_content((80, 20), false),
        ViewerContent::Loading
    ));
    // A result for another picture changes nothing.
    store.on_loaded("mxc://x/other", true, Ok(decoded(10, 10)));
    assert!(matches!(
        store.viewer_content((80, 20), false),
        ViewerContent::Loading
    ));

    store.on_loaded(&image.key, true, Ok(decoded(2000, 1000)));
    assert_eq!(store.viewer_pixels(), Some((2000, 1000)));
    match store.viewer_content((80, 20), false) {
        ViewerContent::Ready(encoded) => assert_eq!(encoded.size, (80, 20)),
        _ => panic!("not ready"),
    }
    // The message's picture works again too.
    assert_eq!(store.failure(&image.key), None);
    assert!(store.inline(&image.key, (40, 10), false).is_some());

    store.close_viewer();
    assert!(!store.viewer_open());
    // A late result for the closed viewer is ignored.
    store.on_loaded(&image.key, true, Err("late".into()));
    assert!(!store.viewer_open());
}

#[test]
fn viewer_failure_is_reported() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let image = remote_image("mxc://x/a", None);
    store.open_viewer(&image);
    store.on_loaded(&image.key, true, Err("too large (34 MB)".into()));
    assert!(matches!(
        store.viewer_content((80, 20), false),
        ViewerContent::Failed("too large (34 MB)")
    ));
}

#[test]
fn custom_emoji_pictures_are_only_fetched_for_kitty_and_a_few_at_a_time() {
    // Half blocks or pictures off: the names stay, nothing is fetched.
    for graphics in [Graphics::halfblocks(), Graphics::off()] {
        let mut store = ImageStore::new(graphics);
        store.begin_frame();
        store.request_emote("mxc://example.org/blob");
        assert!(store.take_emote_requests().is_empty());
        assert!(!store.emote_pictures());
        assert!(!store.emote_ready("mxc://example.org/blob"));
    }

    let mut store = ImageStore::new(kitty());
    store.begin_frame();
    // Only plain `mxc://` addresses are asked for.
    for bad in ["https://example.org/blob", "mxc://example.org/a/b", ""] {
        store.request_emote(bad);
    }
    assert!(store.take_emote_requests().is_empty());

    // A screen full of new ones: a few are on their way, the rest wait.
    let urls: Vec<String> = (0..20).map(|n| format!("mxc://example.org/e{n}")).collect();
    for url in &urls {
        store.request_emote(url);
    }
    let first = store.take_emote_requests();
    assert_eq!(first.len(), EMOTE_IN_FLIGHT);
    // Asked again on the next frame: nothing more while those are on their way.
    store.begin_frame();
    for url in &urls {
        store.request_emote(url);
    }
    assert!(store.take_emote_requests().is_empty());
    // One answer makes room for one more.
    store.on_emote(&first[0], Ok(decoded(64, 64)));
    store.begin_frame();
    for url in &urls {
        store.request_emote(url);
    }
    assert_eq!(store.take_emote_requests(), [urls[EMOTE_IN_FLIGHT].clone()]);
}

#[test]
fn the_pause_before_a_failed_picture_is_asked_for_again_doubles_up_to_a_limit() {
    let minutes = |failures| retry_wait(failures).as_secs() / 60;
    assert_eq!(
        (1..=7).map(minutes).collect::<Vec<_>>(),
        [1, 2, 4, 8, 16, 30, 30]
    );
    assert_eq!(minutes(u32::MAX), 30);
}

/// A failed picture is fetched again only once its pause is over and only as it is
/// drawn again; the pause then doubles. (The clock is the pause's end, set by hand.)
#[test]
fn a_failed_custom_emoji_picture_is_tried_again_after_a_growing_pause() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://example.org/flaky";
    let due = |store: &mut ImageStore| {
        store.emotes.get_mut(url).unwrap().state = SmallState::Failed {
            retry_at: Instant::now(),
        };
    };
    store.begin_frame();
    store.request_emote(url);
    assert_eq!(store.take_emote_requests().len(), 1);
    store.on_emote(url, Err("could not be loaded".into()));
    assert_eq!(store.emotes[url].failures, 1);

    // Within the pause, drawn again and again: nothing is asked for.
    store.begin_frame();
    store.request_emote(url);
    assert!(store.take_emote_requests().is_empty());

    // Over, but not drawn: nothing happens.
    due(&mut store);
    store.begin_frame();
    assert!(store.take_emote_requests().is_empty());
    assert!(matches!(store.emotes[url].state, SmallState::Failed { .. }));

    // Over, and drawn: asked for once, and the name stays while it loads.
    store.request_emote(url);
    assert_eq!(store.take_emote_requests(), [url]);
    assert!(!store.emote_ready(url));
    store.request_emote(url);
    assert!(store.take_emote_requests().is_empty());

    // Failing again waits twice as long.
    store.on_emote(url, Err("could not be loaded".into()));
    assert_eq!(store.emotes[url].failures, 2);
    let SmallState::Failed { retry_at } = store.emotes[url].state else {
        panic!("failed");
    };
    assert!(retry_at > Instant::now() + Duration::from_secs(100));

    // And a later try that works is drawn.
    due(&mut store);
    store.request_emote(url);
    assert_eq!(store.take_emote_requests(), [url]);
    store.on_emote(url, Ok(decoded(64, 64)));
    assert!(store.emote_ready(url));
    assert_eq!(store.emotes[url].failures, 0);
}

/// Failed pictures that are all due at once are fetched a few at a time.
#[test]
fn failed_pictures_due_at_once_are_fetched_only_a_few_at_a_time() {
    let mut store = ImageStore::new(kitty());
    let urls: Vec<String> = (0..EMOTE_IN_FLIGHT + 3)
        .map(|n| format!("mxc://example.org/e{n}"))
        .collect();
    store.begin_frame();
    for url in &urls {
        store.emotes.insert(
            url.clone(),
            Small {
                state: SmallState::Failed {
                    retry_at: Instant::now(),
                },
                used: 0,
                failures: 1,
                timeouts: 0,
            },
        );
    }
    store.request_emotes(urls.iter().map(String::as_str));
    assert_eq!(store.take_emote_requests().len(), EMOTE_IN_FLIGHT);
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
    store.avatars.get_mut(url).unwrap().state = SmallState::Failed {
        retry_at: Instant::now(),
    };
    store.begin_frame();
    assert!(store.request_avatar(url).is_none());
    assert!(store.take_avatar_requests().is_empty());
}

#[test]
fn a_custom_emoji_picture_that_arrives_changes_the_layout_and_one_that_fails_does_not() {
    let mut store = ImageStore::new(kitty());
    let (good, bad) = ("mxc://example.org/good", "mxc://example.org/bad");
    store.begin_frame();
    store.request_emote(good);
    store.request_emote(bad);
    assert_eq!(store.take_emote_requests().len(), 2);
    assert!(!store.emote_ready(good));
    assert!(store.emote(good, EMOTE_CELLS, false).is_none());

    let before = store.emote_rev;
    store.on_emote(bad, Err("could not be loaded".into()));
    assert_eq!(store.emote_rev, before);
    assert!(!store.emote_ready(bad));
    // A failure is not asked for again at once.
    store.request_emote(bad);
    assert!(store.take_emote_requests().is_empty());

    store.on_emote(good, Ok(decoded(128, 64)));
    assert!(store.emote_rev > before);
    assert!(store.emote_ready(good));
    // Nothing new is sent to the terminal while a popup may cover it.
    assert!(store.emote(good, EMOTE_CELLS, true).is_none());
    let encoded = store.emote(good, EMOTE_CELLS, false).unwrap();
    assert_eq!(encoded.size, EMOTE_CELLS);
    // The whole box, 2x10 by 20 pixels, transparent where the picture is not.
    assert_eq!(encoded.bytes, 20 * 20 * 4);
    assert!(!encoded.shown);
    store.sent_emote(good, EMOTE_CELLS, 4, 2);
    store.verify(|x, y| (x, y) == (4, 2));
    assert!(store.emote(good, EMOTE_CELLS, true).unwrap().shown);

    // A late or unasked-for answer changes nothing.
    let rev = store.emote_rev;
    store.on_emote(good, Ok(decoded(10, 10)));
    store.on_emote("mxc://example.org/never", Ok(decoded(10, 10)));
    assert_eq!(store.emote_rev, rev);
    assert!(!store.emote_ready("mxc://example.org/never"));

    // Logging out forgets them, and the lines show names again.
    store.clear();
    assert!(!store.emote_ready(good));
    assert!(store.emote_rev > rev);
}

#[test]
fn a_custom_emoji_whose_data_is_painted_over_goes_with_another_copy_in_the_next_frame() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://example.org/blob";
    store.begin_frame();
    store.request_emote(url);
    store.on_emote(url, Ok(decoded(64, 64)));

    // The copy at (2, 3) carries the data, and something drawn later in the frame
    // goes over it: the picture is freed, and the frame is to be drawn again.
    assert!(!store.emote_painted_over(2, 3));
    assert!(store.emote(url, EMOTE_CELLS, false).is_some());
    store.sent_emote(url, EMOTE_CELLS, 2, 3);
    store.verify(|_, _| false);
    assert!(store.take_redraw());
    assert!(!store.take_redraw());
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 1);

    // Then that cell is passed over, and the copy at (10, 5) carries it.
    store.begin_frame();
    assert!(store.emote_painted_over(2, 3));
    assert!(store.emote(url, EMOTE_CELLS, true).is_none());
    assert!(!store.emote(url, EMOTE_CELLS, false).unwrap().shown);
    store.sent_emote(url, EMOTE_CELLS, 10, 5);
    store.verify(|x, y| (x, y) == (10, 5));
    assert!(!store.take_redraw());
    assert!(!store.emote_painted_over(2, 3));

    // From then on every copy refers to it, wherever it is: nothing is sent or
    // freed again, and no frame asks for another.
    for _ in 0..3 {
        store.begin_frame();
        assert!(store.emote(url, EMOTE_CELLS, false).unwrap().shown);
        store.verify(|_, _| false);
        assert!(!store.take_redraw());
        assert!(store.cleanup_sequence(false).is_empty());
    }
}

#[test]
fn custom_emoji_pictures_have_their_own_limit() {
    let mut store = ImageStore::new(kitty());
    for n in 0..EMOTE_ENTRIES + 20 {
        store.begin_frame();
        let url = format!("mxc://x/e{n}");
        store.request_emote(&url);
        store.on_emote(&url, Ok(decoded(64, 64)));
        assert!(store.emote(&url, EMOTE_CELLS, false).is_some());
    }
    assert_eq!(store.emotes.len(), EMOTE_ENTRIES);
    // The oldest are gone, their copies in the terminal are freed, and room
    // pictures and pictures in messages are not touched by any of it.
    assert!(!store.emote_ready("mxc://x/e0"));
    assert!(store.emote_ready(&format!("mxc://x/e{}", EMOTE_ENTRIES + 19)));
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 20);
    assert!(store.entries.is_empty() && store.avatars.is_empty());
}

/// In a line of text, and big in two or three rows: each is made once, all of them
/// stay while they are drawn, and all go with the picture.
#[test]
fn a_custom_emoji_is_made_for_each_size_it_is_drawn_at() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://x/blob";
    store.request_emote(url);
    store.on_emote(url, Ok(decoded(128, 128)));
    let sizes = [EMOTE_CELLS, (4, 2), (6, 3)];
    for _ in 0..3 {
        store.begin_frame();
        for cells in sizes {
            let made = store.emote(url, cells, false).unwrap();
            assert_eq!(made.size, cells);
            let pixels = usize::from(cells.0) * 10 * usize::from(cells.1) * 20;
            assert_eq!(made.bytes, pixels * 4);
            if !made.shown {
                store.sent_emote(url, cells, cells.0, cells.1);
            }
        }
        store.verify(|_, _| true);
    }
    // Each was sent once, and is told apart from the others when it is painted over.
    assert!(
        sizes
            .iter()
            .all(|cells| store.emote(url, *cells, true).is_some())
    );
    store.begin_frame();
    let small = store.emotes.get_mut(url).unwrap();
    let SmallState::Ready { encoded, .. } = &mut small.state else {
        panic!("the picture is there");
    };
    assert_eq!(encoded.len(), 3);
    encoded[1].shown = false;
    assert!(store.emote(url, (4, 2), false).is_some());
    store.sent_emote(url, (4, 2), 7, 7);
    store.verify(|_, _| false);
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 1);
    assert!(store.emote(url, EMOTE_CELLS, true).unwrap().shown);
    assert!(store.emote(url, (6, 3), true).unwrap().shown);
}

/// Large ones are kept by the memory they take, not only by their number; those on
/// screen stay whatever they take.
#[test]
fn custom_emoji_pictures_have_a_limit_of_memory_too() {
    let mut store = ImageStore::new(kitty());
    let bytes = |store: &ImageStore| store.emotes.values().map(Small::bytes).sum::<usize>();
    for n in 0..EMOTE_ENTRIES {
        store.begin_frame();
        let url = format!("mxc://x/e{n}");
        store.request_emote(&url);
        store.on_emote(&url, Ok(decoded(128, 128)));
        for cells in [EMOTE_CELLS, (6, 3)] {
            assert!(store.emote(&url, cells, false).is_some());
        }
        assert!(bytes(&store) <= EMOTE_BYTES, "{n}: {}", bytes(&store));
    }
    assert!(store.emotes.len() > 60, "{}", store.emotes.len());
    assert!(store.emotes.len() < EMOTE_ENTRIES);
    assert!(!store.emote_ready("mxc://x/e0"));
    assert!(store.emote_ready(&format!("mxc://x/e{}", EMOTE_ENTRIES - 1)));

    // More than fits, all in one frame: none of them is dropped.
    let mut store = ImageStore::new(kitty());
    store.begin_frame();
    let urls: Vec<String> = (0..150).map(|n| format!("mxc://x/e{n}")).collect();
    for url in &urls {
        store.request_emote(url);
        store.on_emote(url, Ok(decoded(128, 128)));
        assert!(store.emote(url, EMOTE_CELLS, false).is_some());
    }
    assert!(bytes(&store) > EMOTE_BYTES);
    assert!(urls.iter().all(|url| store.emote_ready(url)));
    // The next frame that adds one drops those not on screen any more.
    store.begin_frame();
    store.request_emote("mxc://x/new");
    store.on_emote("mxc://x/new", Ok(decoded(128, 128)));
    assert!(store.emote("mxc://x/new", EMOTE_CELLS, false).is_some());
    assert!(bytes(&store) <= EMOTE_BYTES);
}

/// One asked for long ago (a reaction's, not drawn since) that arrives when the memory
/// is used up: what was on screen before it goes, not the one just fetched.
#[test]
fn a_custom_emoji_that_arrives_late_is_not_dropped_for_the_room_it_takes() {
    let mut store = ImageStore::new(kitty());
    store.begin_frame();
    store.request_emote("mxc://x/late");
    for n in 0..EMOTE_BYTES / (128 * 128 * 4) {
        store.begin_frame();
        let url = format!("mxc://x/e{n}");
        store.request_emote(&url);
        store.on_emote(&url, Ok(decoded(128, 128)));
    }
    let bytes = |store: &ImageStore| store.emotes.values().map(Small::bytes).sum::<usize>();
    assert_eq!(bytes(&store), EMOTE_BYTES);
    assert!(store.emote_ready("mxc://x/e0"));
    store.begin_frame();
    store.on_emote("mxc://x/late", Ok(decoded(128, 128)));
    assert!(store.emote_ready("mxc://x/late"));
    assert!(!store.emote_ready("mxc://x/e0"));
    assert!(store.emote_ready("mxc://x/e1"));
    assert_eq!(bytes(&store), EMOTE_BYTES);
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
fn browser_store_skips_oversized_encrypted_without_thumbnail() {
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

    let huge_no_thumb = ImageInfo {
        key: "mxc://example.org/huge".into(),
        source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
            full: encrypted("mxc://example.org/huge"),
            thumbnail: None,
        })),
        name: "photo.png".into(),
        caption: None,
        dimensions: Some((8000, 8000)),
        size: Some(2_200_000),
        mime: Some("image/png".into()),
        sticker: false,
        blurhash: None,
        animated: None,
    };
    let photo_12mp_no_thumb = ImageInfo {
        key: "mxc://example.org/12mp".into(),
        dimensions: Some((4032, 3024)),
        ..huge_no_thumb.clone()
    };
    let huge_with_thumb = ImageInfo {
        key: "mxc://example.org/with-thumb".into(),
        source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
            full: encrypted("mxc://example.org/with-thumb"),
            thumbnail: Some((encrypted("mxc://example.org/thumb"), Some(90_000))),
        })),
        ..huge_no_thumb.clone()
    };

    // Browser: >50 MP encrypted picture without thumbnail fails immediately without
    // emitting any inline or viewer fetch request, while 12 MP (<= 50 MP) is allowed
    // for `createImageBitmap`.
    let mut browser = ImageStore::new(Graphics::halfblocks());
    browser.set_platform(Platform::Browser);
    browser.begin_frame();
    assert!(matches!(
        browser.slot(&photo_12mp_no_thumb, 80),
        Slot::Cells(_, _)
    ));
    assert_eq!(
        browser.slot(&huge_no_thumb, 80),
        Slot::Failed("too large to show here".to_owned())
    );
    browser.request(&huge_no_thumb);
    assert!(browser.take_requests().is_empty());
    assert_eq!(
        browser.failure(&huge_no_thumb.key),
        Some("too large to show here")
    );
    browser.open_viewer(&huge_no_thumb);
    assert!(browser.take_requests().is_empty());
    assert!(matches!(
        browser.viewer_content((40, 20), false),
        ViewerContent::Failed("too large to show here")
    ));

    // Browser: same huge encrypted picture WITH a sender thumbnail is still requested.
    assert!(matches!(
        browser.slot(&huge_with_thumb, 80),
        Slot::Cells(_, _)
    ));
    browser.request(&huge_with_thumb);
    assert_eq!(browser.take_requests().len(), 1);
    browser.open_viewer(&huge_with_thumb);
    assert_eq!(browser.take_requests().len(), 1);

    // Terminal: never skips download for browser limits.
    let mut terminal = ImageStore::new(Graphics::halfblocks());
    terminal.begin_frame();
    assert!(matches!(
        terminal.slot(&huge_no_thumb, 80),
        Slot::Cells(_, _)
    ));
    terminal.request(&huge_no_thumb);
    assert_eq!(terminal.take_requests().len(), 1);
    terminal.open_viewer(&huge_no_thumb);
    assert_eq!(terminal.take_requests().len(), 1);
}

#[test]
fn browser_emotes_queue_store_rescale_backoff_and_clear() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    assert!(store.browser_emotes());
    assert!(store.emote_pictures());
    store.begin_frame();
    let url_static = "mxc://example.org/blob-static";
    let url_anim = "mxc://example.org/blob-anim";
    store.request_emotes([url_static, url_anim]);
    let reqs = store.take_emote_requests();
    assert_eq!(reqs, vec![url_static, url_anim]);
    assert!(!store.emote_ready(url_static));

    // Compact static PNG stores directly and exposes opaque id to both AvatarLayer and picker.
    let png = b"\x89PNG\r\n\x1a\nstatic-emote".to_vec();
    store.on_emote_bytes(url_static, png.clone(), "image/png", (64, 64));
    assert!(store.emote_ready(url_static));
    let (id, bytes, mime) = store.emote_image(url_static).expect("browser emote ready");
    assert_eq!(bytes, png.as_slice());
    assert_eq!(mime, "image/png");
    assert!(store.has_avatar(id));
    assert_eq!(store.avatar_bytes(id), Some((png.as_slice(), "image/png")));
    assert!(store.place_emote(url_static, Rect::new(4, 2, 2, 1), false));
    assert_eq!(store.avatar_placements().len(), 1);
    assert_eq!(store.avatar_placements()[0].kind, AvatarKind::Emote);
    assert_eq!(store.avatar_placements()[0].id, id);

    // Covered placement omits the emote so it cannot poke over a modal.
    store.begin_frame();
    assert!(!store.place_emote(url_static, Rect::new(4, 2, 2, 1), true));
    assert!(store.avatar_placements().is_empty());

    // Animated GIF queues browser-side downscale instead of storing raw frames.
    store.on_emote_bytes(url_anim, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
    assert!(!store.emote_ready(url_anim));
    let reqs = store.take_os_requests();
    let rescale_id = match reqs.as_slice() {
        [
            OsRequest::DownscaleAvatar {
                id, crop: false, ..
            },
        ] => *id,
        other => {
            panic!("expected DownscaleAvatar(crop=false) for animated emote, got {other:?}")
        }
    };
    assert!(store.has_pending_avatar_rescale(rescale_id));
    assert!(store.on_browser_avatar_scaled(
        rescale_id,
        Ok((b"\x89PNG\r\n\x1a\nstill".to_vec(), "image/png")),
    ));
    assert!(store.emote_ready(url_anim));
    assert!(!store.has_pending_avatar_rescale(rescale_id));

    // Failure enters retry cooldown and hides emote_ready until cooldown passes.
    let rev_before = store.emote_rev;
    store.on_browser_avatar_failed(id);
    assert!(store.emote_rev > rev_before);
    assert!(!store.emote_ready(url_static));

    // Clear wipes all browser emote bytes, requests, and placements.
    store.clear();
    assert!(!store.has_avatar(id));
    assert!(!store.emote_ready(url_static));
    assert!(!store.emote_ready(url_anim));
    assert_eq!(store.emote_bytes_total, 0);
    assert!(store.avatar_placements().is_empty());
}

#[test]
fn browser_late_emote_arrival_refreshes_used_before_eviction() {
    let png = b"\x89PNG\r\n\x1a\nlate".to_vec();

    // 1. Direct `on_emote_bytes` arrival path into a full BROWSER_EMOTE_BYTES cache:
    //    without `small.used = self.frame`, `late_url` (`used = 1`) would be evicted
    //    immediately when its bytes push total past BROWSER_EMOTE_BYTES.
    {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        let late_url = "mxc://example.org/late-direct";
        store.begin_frame();
        store.request_emotes([late_url]);
        assert_eq!(store.take_emote_requests(), [late_url]);

        let fill = vec![0x42u8; 64 * 1024];
        for i in 0..BROWSER_EMOTE_ENTRIES - 2 {
            let url = format!("mxc://example.org/fill-{i}");
            store.frame = (i as u64) + 2;
            store.request_emotes([url.as_str()]);
            let _ = store.take_emote_requests();
            store.on_emote_bytes(&url, fill.clone(), "image/png", (32, 32));
        }
        // One 128 KiB scaled entry fills total to exactly BROWSER_EMOTE_BYTES (16 MiB)
        // while keeping total entries at BROWSER_EMOTE_ENTRIES (256).
        let extra_url = "mxc://example.org/fill-extra";
        store.frame = (BROWSER_EMOTE_ENTRIES as u64) + 10;
        store.request_emotes([extra_url]);
        let _ = store.take_emote_requests();
        store.on_emote_bytes(extra_url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
        let reqs = store.take_os_requests();
        let [OsRequest::DownscaleAvatar { id: extra_id, .. }] = reqs.as_slice() else {
            panic!("expected DownscaleAvatar for fill-extra");
        };
        assert!(
            store.on_browser_avatar_scaled(*extra_id, Ok((vec![0x43u8; 128 * 1024], "image/png")))
        );
        assert_eq!(store.emotes.len(), BROWSER_EMOTE_ENTRIES);
        assert_eq!(store.emote_bytes_total, BROWSER_EMOTE_BYTES);

        // Late arrival pushes total to 16 MiB + 64 KiB, forcing byte eviction.
        store.frame = (BROWSER_EMOTE_ENTRIES as u64) + 50;
        store.on_emote_bytes(late_url, fill, "image/png", (32, 32));
        assert!(
            store.emote_ready(late_url),
            "late direct emote must refresh used before evict_emotes()"
        );
        assert!(store.emotes.len() <= BROWSER_EMOTE_ENTRIES);
        assert!(store.emote_bytes_total <= BROWSER_EMOTE_BYTES);
    }

    // 2. Async `finish_browser_emote_scale` arrival path into a full byte budget cache.
    {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        let late_url = "mxc://example.org/late-scaled";
        store.begin_frame();
        store.request_emotes([late_url]);
        let _ = store.take_emote_requests();
        store.on_emote_bytes(late_url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
        let reqs = store.take_os_requests();
        let [OsRequest::DownscaleAvatar { id: scale_id, .. }] = reqs.as_slice() else {
            panic!("expected DownscaleAvatar");
        };
        let scale_id = *scale_id;

        // Fill to BROWSER_EMOTE_BYTES with 2 MiB scaled PNGs across earlier frames
        // (stays far below BROWSER_EMOTE_ENTRIES so eviction is purely byte-driven).
        let chunk = vec![1u8; 2 * 1024 * 1024];
        for i in 0..8usize {
            let url = format!("mxc://example.org/big-{i}");
            store.frame = (i as u64) + 2;
            store.request_emotes([url.as_str()]);
            let _ = store.take_emote_requests();
            store.on_emote_bytes(&url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
            let reqs = store.take_os_requests();
            let [OsRequest::DownscaleAvatar { id: cid, .. }] = reqs.as_slice() else {
                panic!("expected DownscaleAvatar for big-{i}");
            };
            assert!(store.on_browser_avatar_scaled(*cid, Ok((chunk.clone(), "image/png"))));
        }
        assert_eq!(store.emote_bytes_total, BROWSER_EMOTE_BYTES);

        // Scaled emote arrives on frame 50: must evict an older 2 MiB entry and survive!
        store.frame = 50;
        assert!(store.on_browser_avatar_scaled(scale_id, Ok((png, "image/png"))));
        assert!(
            store.emote_ready(late_url),
            "late scaled emote must refresh used before evict_emotes()"
        );
        assert!(store.emote_bytes_total <= BROWSER_EMOTE_BYTES);
    }
}

#[test]
fn browser_picker_with_1000_custom_emoji_respects_cache_and_request_bounds() {
    use crate::action::Action;
    use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
    use crate::modal::{MAX_BROWSER_PICKER_EMOTE_REQUESTS, Modal};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut app = crate::app::App::demo();
    app.set_platform(Platform::Browser);
    let mut catalog = EmoteCatalog::default();
    let emojis: Vec<CustomEmoji> = (0..1000)
        .map(|i| CustomEmoji {
            shortcode: format!("e{i}"),
            url: format!("mxc://example.org/e{i}"),
            body: None,
            pack_name: "Huge".into(),
        })
        .collect();
    catalog.packs.push(EmotePack {
        id: "huge-pack".into(),
        room_id: Some("!huge:example.org".into()),
        state_key: Some(String::new()),
        name: "Huge".into(),
        is_enabled_globally: false,
        emojis,
        stickers: Vec::new(),
    });
    app.perform(Action::OpenEmoji);
    if let Some(Modal::Emoji(picker)) = &mut app.modal {
        picker.set_custom(&catalog);
    }
    let custom_indices: Vec<usize> = {
        let Some(Modal::Emoji(picker)) = &app.modal else {
            panic!("picker open");
        };
        (0..picker.results.len())
            .filter(|&i| matches!(picker.results[i], crate::modal::Pick::Custom(_)))
            .collect()
    };
    assert_eq!(custom_indices.len(), 1000);

    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    // Before the browser reports visible tiles, zero custom emoji are requested.
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    assert!(app.images.take_emote_requests().is_empty());

    // Slide a 64-tile visible window across all 1,000 custom emoji, answering every
    // request with a 64 KiB PNG (64 MiB total across the pack > 16 MiB budget).
    let payload = vec![0x42u8; 64 * 1024];
    let mut seen_requests = 0usize;
    for start in (0..1000).step_by(32) {
        let end = (start + 64).min(1000);
        let window = custom_indices[start..end].to_vec();
        app.set_browser_visible_emotes(window);
        // Pump enough frames for EMOTE_IN_FLIGHT batches to drain.
        for _ in 0..12 {
            term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
            let reqs = app.images.take_emote_requests();
            assert!(reqs.len() <= MAX_BROWSER_PICKER_EMOTE_REQUESTS);
            if reqs.is_empty() {
                break;
            }
            seen_requests += reqs.len();
            for url in reqs {
                app.images
                    .on_emote_bytes(&url, payload.clone(), "image/png", (64, 64));
            }
            assert!(app.images.emote_bytes_by_id.len() <= BROWSER_EMOTE_ENTRIES);
            assert!(app.images.emote_bytes_total <= BROWSER_EMOTE_BYTES);
        }
    }
    assert!(
        seen_requests > 100,
        "expected sliding window to fetch emotes"
    );
    assert!(app.images.emote_bytes_by_id.len() <= BROWSER_EMOTE_ENTRIES);
    assert!(app.images.emote_bytes_total <= BROWSER_EMOTE_BYTES);
}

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
    assert!(kitty_store.avatar_bytes_by_id.is_empty());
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
    assert_eq!(web_store.avatar_bytes_by_id.len(), 1);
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
    store.emotes.insert(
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
    assert!(store.avatars.contains_key("mxc://example.org/av"));
    assert!(store.emotes.contains_key("mxc://example.org/em"));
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
fn viewer_generation_increments_on_open_and_step_and_clears_on_close() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let first = remote_image("mxc://example.org/gen-1", Some((400, 300)));
    let second = remote_image("mxc://example.org/gen-2", Some((400, 300)));

    assert_eq!(store.viewer_generation(), None);

    store.open_viewer(&first);
    let g1 = store.viewer_generation().expect("open viewer has gen");
    assert!(g1 >= 1);

    // Stepping to another picture increments the generation immediately.
    store.open_viewer(&second);
    let g2 = store.viewer_generation().expect("stepped viewer has gen");
    assert!(g2 > g1);

    // Stepping to the same media key (e.g. two messages sharing an mxc:// URL) also bumps it.
    store.open_viewer(&second);
    let g3 = store.viewer_generation().expect("re-opened viewer has gen");
    assert!(g3 > g2);

    // Opening a video-without-still entry bumps it too.
    store.open_viewer_without_picture(&first, "no still picture");
    let g4 = store
        .viewer_generation()
        .expect("placeholder viewer has gen");
    assert!(g4 > g3);

    // Closing clears the active generation back to None; reopening continues monotonically.
    store.close_viewer();
    assert_eq!(store.viewer_generation(), None);
    store.open_viewer(&first);
    let g5 = store.viewer_generation().expect("reopened viewer has gen");
    assert!(g5 > g4);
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
    let actual_bytes: usize = store
        .avatar_bytes_by_id
        .values()
        .map(|a| a.bytes.len())
        .sum();
    assert_eq!(store.avatar_bytes_total, actual_bytes);
    assert!(
        actual_bytes <= BROWSER_AVATAR_BYTES,
        "retained avatar bytes ({actual_bytes}) exceeded {BROWSER_AVATAR_BYTES}"
    );
    assert!(
        store.avatar_bytes_by_id.len() < 80,
        "byte eviction should have dropped oldest avatars before hitting 128 entries"
    );

    // Clearing resets the running byte counter cleanly.
    store.clear();
    assert_eq!(store.avatar_bytes_total, 0);
    assert!(store.avatar_bytes_by_id.is_empty());
}

/// Discriminates `images N1` store-side cancellation: superseding an avatar rescale or
/// evicting a `Loading` avatar removes its old id from `pending_avatar_rescales` so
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

    // 2. Eviction: filling past `max_avatar_entries()` evicts the oldest Loading avatar
    //    and removes `second_id` from `pending_avatar_rescales`.
    let cap = store.max_avatar_entries();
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
    let first_wait = match store.avatars.get(url).unwrap().state {
        SmallState::RetryLater { retry_at: Some(at) } => {
            at.saturating_duration_since(Instant::now())
        }
        _ => panic!("expected SmallState::RetryLater with deadline"),
    };
    store.avatars.get_mut(url).unwrap().state = SmallState::RetryLater {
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
    let second_wait = match store.avatars.get(url).unwrap().state {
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
            store.avatars[url].state,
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
                store.avatars[hang_url].state,
                SmallState::RetryLater { retry_at: Some(_) }
            ));
            store.expire_avatar_retry_for_test(hang_url);
        } else {
            assert!(matches!(
                store.avatars[hang_url].state,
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
        store.avatars[bad_url].state,
        SmallState::Failed { .. }
    ));
    store.avatars.get_mut(bad_url).unwrap().state = SmallState::Failed {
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

/// Discriminates `R3-1` store retry: a picture rejected with `BUSY_DOWNLOAD` is retried
/// automatically after its cooldown, while ordinary failures are not auto-retried.
#[test]
fn busy_picture_download_retries_after_cooldown_while_normal_failure_stays_failed() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let info = ImageInfo {
        key: "mxc://example.org/busy-pic".to_owned(),
        name: "photo.png".to_owned(),
        caption: None,
        size: Some(4096),
        dimensions: Some((100, 100)),
        mime: Some("image/png".to_owned()),
        sticker: false,
        blurhash: None,
        animated: None,
        source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
            full: matrix_sdk::ruma::events::room::MediaSource::Plain(
                "mxc://example.org/busy-pic".into(),
            ),
            thumbnail: None,
        })),
    };
    store.begin_frame();
    store.request(&info);
    assert_eq!(store.take_requests().len(), 1);

    store.on_loaded(
        &info.key,
        false,
        Err(crate::matrix::BUSY_DOWNLOAD.to_owned()),
    );
    assert_eq!(store.failure(&info.key), Some(crate::matrix::BUSY_DOWNLOAD));
    // Before cooldown expires: not re-requested yet.
    store.begin_frame();
    store.request(&info);
    assert!(store.take_requests().is_empty());

    // Expire busy cooldown while off screen: `tick()` wakes exactly ONCE, then stays
    // quiet on subsequent ticks, and drawing the picture later still triggers the retry.
    store.busy_picture_retries.insert(
        info.key.clone(),
        Some(Instant::now() - Duration::from_millis(1)),
    );
    assert!(store.tick(), "elapsed busy picture retry must wake once");
    assert!(
        !store.tick(),
        "off-screen elapsed busy picture retry must not keep waking subsequent ticks"
    );
    store.begin_frame();
    store.request(&info);
    assert_eq!(store.take_requests().len(), 1);

    // Permanent failure clears busy retry and does not auto-retry.
    store.on_loaded(&info.key, false, Err("could not be loaded".to_owned()));
    assert!(!store.busy_picture_retries.contains_key(&info.key));
    store.begin_frame();
    store.request(&info);
    assert!(store.take_requests().is_empty());
}

/// A4-6: A panic on the viewer encoder thread still delivers `EncodeDone { encoded: None }`
/// so `viewer.encoding` clears and the viewer shows a failure instead of hanging forever.
#[tokio::test]
async fn viewer_encoder_thread_panic_clears_encoding_guard() {
    let mut store = ImageStore::new(Graphics::halfblocks());
    let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
    store.set_encoder(sender.clone());
    let img = remote_image("mxc://example.org/viewer-panic", Some((64, 64)));
    store.open_viewer(&img);
    store.on_loaded(&img.key, true, Ok(decoded(64, 64)));

    // Simulate an in-flight encoding spawned via `spawn_viewer_encode` that panics.
    let size = (20, 10);
    store.viewer.as_mut().unwrap().encoding = Some(size);
    super::spawn_viewer_encode(sender, img.key.clone(), size, || {
        panic!("synthetic viewer encoder panic");
    });

    let done = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for EncodeDone")
        .expect("encoder channel closed");
    assert!(matches!(
        &done,
        EncodeDone::Viewer { key, size: made_for, encoded: None }
            if *key == img.key && *made_for == size
    ));

    store.on_encoded(done);
    assert!(
        store.viewer.as_ref().unwrap().encoding.is_none(),
        "viewer.encoding must clear after encoder panic"
    );
    assert!(matches!(
        store.viewer_content(size, false),
        ViewerContent::Failed(_)
    ));
}
