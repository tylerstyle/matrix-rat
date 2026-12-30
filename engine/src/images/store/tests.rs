use super::*;
use crate::images::testing::*;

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
    let with_the_reason = store.layout_rev;
    assert!(matches!(store.slot(&info, 80), Slot::Failed(_)));
    store.request(&info);
    assert_eq!(store.take_requests().len(), 1);
    // It has a place again, where the line with the reason stood: the rows are laid out for it.
    assert!(matches!(store.slot(&info, 80), Slot::Cells(..)));
    assert_ne!(store.layout_rev, with_the_reason);

    // Permanent failure clears busy retry and does not auto-retry.
    store.on_loaded(&info.key, false, Err("could not be loaded".to_owned()));
    assert!(!store.busy_picture_retries.contains_key(&info.key));
    store.begin_frame();
    store.request(&info);
    assert!(store.take_requests().is_empty());
}
