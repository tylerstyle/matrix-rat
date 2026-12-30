use super::{BROWSER_EMOTE_BYTES, BROWSER_EMOTE_ENTRIES, EMOTE_BYTES, EMOTE_ENTRIES};
use crate::app::OsRequest;
use crate::images::store::small::{Small, SmallState};
use crate::images::store::{AvatarKind, AvatarScaleError, ImageStore};
use crate::images::testing::{decoded, kitty};
use crate::images::{EMOTE_CELLS, EMOTE_IN_FLIGHT, Graphics};
use crate::platform::Platform;
use crate::time::Instant;
use ratatui::layout::Rect;
use std::time::Duration;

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

/// A failed picture is fetched again only once its pause is over and only as it is
/// drawn again; the pause then doubles. (The clock is the pause's end, set by hand.)
#[test]
fn a_failed_custom_emoji_picture_is_tried_again_after_a_growing_pause() {
    let mut store = ImageStore::new(kitty());
    let url = "mxc://example.org/flaky";
    let due = |store: &mut ImageStore| {
        store.emotes.items.get_mut(url).unwrap().state = SmallState::Failed {
            retry_at: Instant::now(),
        };
    };
    store.begin_frame();
    store.request_emote(url);
    assert_eq!(store.take_emote_requests().len(), 1);
    store.on_emote(url, Err("could not be loaded".into()));
    assert_eq!(store.emotes.items[url].failures, 1);

    // Within the pause, drawn again and again: nothing is asked for.
    store.begin_frame();
    store.request_emote(url);
    assert!(store.take_emote_requests().is_empty());

    // Over, but not drawn: nothing happens.
    due(&mut store);
    store.begin_frame();
    assert!(store.take_emote_requests().is_empty());
    assert!(matches!(
        store.emotes.items[url].state,
        SmallState::Failed { .. }
    ));

    // Over, and drawn: asked for once, and the name stays while it loads.
    store.request_emote(url);
    assert_eq!(store.take_emote_requests(), [url]);
    assert!(!store.emote_ready(url));
    store.request_emote(url);
    assert!(store.take_emote_requests().is_empty());

    // Failing again waits twice as long.
    store.on_emote(url, Err("could not be loaded".into()));
    assert_eq!(store.emotes.items[url].failures, 2);
    let SmallState::Failed { retry_at } = store.emotes.items[url].state else {
        panic!("failed");
    };
    assert!(retry_at > Instant::now() + Duration::from_secs(100));

    // And a later try that works is drawn.
    due(&mut store);
    store.request_emote(url);
    assert_eq!(store.take_emote_requests(), [url]);
    store.on_emote(url, Ok(decoded(64, 64)));
    assert!(store.emote_ready(url));
    assert_eq!(store.emotes.items[url].failures, 0);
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
        store.emotes.items.insert(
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

    let before = store.emote_rev();
    store.on_emote(bad, Err("could not be loaded".into()));
    assert_eq!(store.emote_rev(), before);
    assert!(!store.emote_ready(bad));
    // A failure is not asked for again at once.
    store.request_emote(bad);
    assert!(store.take_emote_requests().is_empty());

    store.on_emote(good, Ok(decoded(128, 64)));
    assert!(store.emote_rev() > before);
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
    let rev = store.emote_rev();
    store.on_emote(good, Ok(decoded(10, 10)));
    store.on_emote("mxc://example.org/never", Ok(decoded(10, 10)));
    assert_eq!(store.emote_rev(), rev);
    assert!(!store.emote_ready("mxc://example.org/never"));

    // Logging out forgets them, and the lines show names again.
    store.clear();
    assert!(!store.emote_ready(good));
    assert!(store.emote_rev() > rev);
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
    assert_eq!(store.emotes.items.len(), EMOTE_ENTRIES);
    // The oldest are gone, their copies in the terminal are freed, and room
    // pictures and pictures in messages are not touched by any of it.
    assert!(!store.emote_ready("mxc://x/e0"));
    assert!(store.emote_ready(&format!("mxc://x/e{}", EMOTE_ENTRIES + 19)));
    assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 20);
    assert!(store.entries.is_empty() && store.avatars.items.is_empty());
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
    let small = store.emotes.items.get_mut(url).unwrap();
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
    let bytes = |store: &ImageStore| store.emotes.items.values().map(Small::bytes).sum::<usize>();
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
    assert!(
        store.emotes.items.len() > 60,
        "{}",
        store.emotes.items.len()
    );
    assert!(store.emotes.items.len() < EMOTE_ENTRIES);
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
    let bytes = |store: &ImageStore| store.emotes.items.values().map(Small::bytes).sum::<usize>();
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
    let rev_before = store.emote_rev();
    store.on_browser_avatar_failed(id);
    assert!(store.emote_rev() > rev_before);
    assert!(!store.emote_ready(url_static));

    // Clear wipes all browser emote bytes, requests, and placements.
    store.clear();
    assert!(!store.has_avatar(id));
    assert!(!store.emote_ready(url_static));
    assert!(!store.emote_ready(url_anim));
    assert_eq!(store.emotes.file_bytes, 0);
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
        assert_eq!(store.emotes.items.len(), BROWSER_EMOTE_ENTRIES);
        assert_eq!(store.emotes.file_bytes, BROWSER_EMOTE_BYTES);

        // Late arrival pushes total to 16 MiB + 64 KiB, forcing byte eviction.
        store.frame = (BROWSER_EMOTE_ENTRIES as u64) + 50;
        store.on_emote_bytes(late_url, fill, "image/png", (32, 32));
        assert!(
            store.emote_ready(late_url),
            "late direct emote must refresh used before evict_emotes()"
        );
        assert!(store.emotes.items.len() <= BROWSER_EMOTE_ENTRIES);
        assert!(store.emotes.file_bytes <= BROWSER_EMOTE_BYTES);
    }

    // 2. Async `on_browser_avatar_scaled` arrival path into a full byte budget cache.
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
        assert_eq!(store.emotes.file_bytes, BROWSER_EMOTE_BYTES);

        // Scaled emote arrives on frame 50: must evict an older 2 MiB entry and survive!
        store.frame = 50;
        assert!(store.on_browser_avatar_scaled(scale_id, Ok((png, "image/png"))));
        assert!(
            store.emote_ready(late_url),
            "late scaled emote must refresh used before evict_emotes()"
        );
        assert!(store.emotes.file_bytes <= BROWSER_EMOTE_BYTES);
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
            assert!(app.images.emotes.files.len() <= BROWSER_EMOTE_ENTRIES);
            assert!(app.images.emotes.file_bytes <= BROWSER_EMOTE_BYTES);
        }
    }
    assert!(
        seen_requests > 100,
        "expected sliding window to fetch emotes"
    );
    assert!(app.images.emotes.files.len() <= BROWSER_EMOTE_ENTRIES);
    assert!(app.images.emotes.file_bytes <= BROWSER_EMOTE_BYTES);
}

/// Nobody presses a key: the frame that asks for it again has to come from the clock.
#[test]
fn a_custom_emoji_whose_scaling_was_put_off_draws_a_frame_when_its_pause_is_over() {
    let url = "mxc://example.org/blob";
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.begin_frame();
    store.request_emotes([url]);
    assert_eq!(store.take_emote_requests(), [url]);
    store.on_emote_bytes(url, b"GIF89a".to_vec(), "image/gif", (64, 64));
    let requests = store.take_os_requests();
    let [OsRequest::DownscaleAvatar { id, .. }] = requests.as_slice() else {
        panic!("the page is asked to scale it: {requests:?}");
    };
    assert!(store.on_browser_avatar_scaled(*id, Err(AvatarScaleError::RetryLater)));
    assert!(!store.tick(), "the pause is not over");

    store.emotes.items.get_mut(url).unwrap().state = SmallState::RetryLater {
        retry_at: Some(Instant::now()),
    };
    assert!(store.tick(), "the pause is over");
    assert!(!store.tick(), "once is enough");
    store.begin_frame();
    store.request_emotes([url]);
    assert_eq!(store.take_emote_requests(), [url]);
}

/// Its lines were laid out with its name when the page could not show it.
#[test]
fn a_custom_emoji_the_page_could_not_show_is_laid_out_again_when_its_pause_is_over() {
    let url = "mxc://example.org/blob";
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.begin_frame();
    store.request_emotes([url]);
    store.on_emote_bytes(url, vec![1; 8], "image/png", (64, 64));
    let (id, ..) = store.emote_image(url).unwrap();
    store.on_browser_avatar_failed(id);
    assert!(!store.emote_ready(url));
    let with_its_name = store.emote_rev();

    store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
    assert!(store.tick(), "the pause is over");
    assert!(store.emote_ready(url));
    assert_ne!(store.emote_rev(), with_its_name);
}

/// A list that is open over the messages draws it before the tick that would have ended the pause.
#[test]
fn a_custom_emoji_drawn_elsewhere_at_the_end_of_its_pause_is_laid_out_again_too() {
    let url = "mxc://example.org/blob";
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    store.begin_frame();
    store.request_emotes([url]);
    store.on_emote_bytes(url, vec![1; 8], "image/png", (64, 64));
    let (id, ..) = store.emote_image(url).unwrap();
    store.on_browser_avatar_failed(id);
    let with_its_name = store.emote_rev();
    let place = Rect::new(4, 2, 2, 1);
    assert!(!store.place_emote(url, place, false));
    assert_eq!(store.emote_rev(), with_its_name);

    store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
    assert!(store.place_emote(url, place, false));
    assert!(!store.tick(), "the pause ended already");
    assert!(store.emote_ready(url));
    assert_ne!(store.emote_rev(), with_its_name);
}

/// Scrolled back to, above it a line with one that was never seen.
#[test]
fn a_custom_emoji_on_screen_does_not_make_room_for_a_new_one_named_before_it() {
    let mut store = ImageStore::new(kitty());
    for n in 0..EMOTE_ENTRIES {
        store.begin_frame();
        let url = format!("mxc://example.org/{n}");
        store.request_emote(&url);
        store.on_emote(&url, Ok(decoded(16, 16)));
    }
    let _ = store.take_emote_requests();
    let (new, old) = ("mxc://example.org/new", "mxc://example.org/0");
    store.begin_frame();
    store.request_emotes([new, old]);
    assert_eq!(store.take_emote_requests(), [new]);
    assert!(store.emote_ready(old));
    assert!(!store.emote_ready("mxc://example.org/1"));
}

/// More than are kept, as all of them were on screen at once, and none is any more. `late` was
/// the first to go, and has not come yet.
fn over_full(late: &str) -> ImageStore {
    let mut store = ImageStore::new(Graphics::halfblocks());
    store.set_platform(Platform::Browser);
    let others: Vec<_> = (0..BROWSER_EMOTE_ENTRIES + 10)
        .map(|n| format!("mxc://example.org/{n}"))
        .collect();
    store.begin_frame();
    store.request_emote(late);
    for url in &others {
        store.request_emote(url);
        store.on_emote_bytes(url, vec![1; 8], "image/png", (64, 64));
    }
    store.begin_frame();
    store.request_emotes(others.iter().map(String::as_str));
    store.begin_frame();
    assert_eq!(store.take_emote_requests().len(), others.len() + 1);
    assert_eq!(store.emotes.items.len(), others.len() + 1);
    store
}

#[test]
fn no_room_is_made_for_a_custom_emoji_before_it_is_there() {
    let late = "mxc://example.org/late";
    let mut store = over_full(late);
    let all = store.emotes.items.len();
    store.on_emote_bytes(late, b"GIF89a".to_vec(), "image/gif", (64, 64));
    let requests = store.take_os_requests();
    let [OsRequest::DownscaleAvatar { id, .. }] = requests.as_slice() else {
        panic!("the page is asked to scale it: {requests:?}");
    };
    assert_eq!(store.emotes.items.len(), all);
    assert!(store.on_browser_avatar_scaled(*id, Ok((vec![1; 8], "image/png"))));
    assert_eq!(store.emotes.items.len(), BROWSER_EMOTE_ENTRIES);
    assert!(store.emote_ready(late));
}

/// The one that failed would be the first to go, and with it the pause before the next try.
#[test]
fn a_custom_emoji_that_fails_late_is_not_asked_for_again_at_once() {
    let late = "mxc://example.org/late";
    let empty = |store: &mut ImageStore| {
        store.on_emote_bytes(late, Vec::new(), "image/png", (64, 64));
    };
    let not_fetched = |store: &mut ImageStore| store.on_emote(late, Err("gone".to_owned()));
    let failures: [&dyn Fn(&mut ImageStore); 2] = [&empty, &not_fetched];
    for (n, fail) in failures.iter().enumerate() {
        let mut store = over_full(late);
        fail(&mut store);
        store.request_emote(late);
        assert!(store.take_emote_requests().is_empty(), "{n}");
        assert_eq!(store.emotes.items[late].failures, 1, "{n}");
    }
}
