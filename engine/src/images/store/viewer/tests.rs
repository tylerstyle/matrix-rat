use super::{EncodeDone, ViewerContent};
use crate::images::Graphics;
use crate::images::store::ImageStore;
use crate::images::testing::{decoded, remote_image};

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
    crate::images::store::viewer::spawn_viewer_encode(sender, img.key.clone(), size, || {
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
