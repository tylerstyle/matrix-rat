use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::config::SyncSettings;

use super::checked_small;
use crate::images::{self, AVATAR_PIXELS};
use crate::matrix::media::tests::{Files, serve, serve_with};
use crate::matrix::media::{FAILED, Media};
use crate::matrix::{MatrixCmd, MatrixEvent, spawn};
use crate::paths::Paths;

#[test]
fn a_small_picture_of_the_browser_is_checked_by_its_beginning() {
    // Minimal valid 96×96 PNG header (IHDR only, truncated before IDAT — a full pixel
    // decoder would fail, proving only header validation runs for browser avatars).
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    hdr.extend_from_slice(&13u32.to_be_bytes());
    hdr.extend_from_slice(b"IHDR");
    hdr.extend_from_slice(&96u32.to_be_bytes());
    hdr.extend_from_slice(&96u32.to_be_bytes());
    hdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    hdr.extend_from_slice(&[0; 4]);

    let ok = checked_small(hdr.clone()).expect("header-only PNG accepted");
    assert_eq!(ok.mime, "image/png");
    assert_eq!(ok.original, (96, 96));
    assert_eq!(ok.bytes, hdr);

    // Non-image junk and decompression-bomb headers (e.g. 7000×7000 PNG = 49 MP,
    // `images H1`) are rejected at the header before any browser decode runs.
    assert!(checked_small(b"not an image".to_vec()).is_err());
    let mut bomb = hdr.clone();
    bomb[16..20].copy_from_slice(&7_000u32.to_be_bytes());
    bomb[20..24].copy_from_slice(&7_000u32.to_be_bytes());
    assert!(checked_small(bomb).is_err());
    let mut huge = hdr;
    huge[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    huge[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    assert!(checked_small(huge).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_emote_rejects_invalid_mxc_without_network_request() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let sent = Arc::new(AtomicU64::new(0));
    let client = serve(sent.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, tx);
    media.fetch_emote("https://example.invalid/not-mxc".to_owned());
    let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("emote reply should arrive immediately")
        .expect("channel open");
    assert!(
        matches!(
            event,
            MatrixEvent::EmotePicture { ref url, result: Err(ref msg) }
                if url == "https://example.invalid/not-mxc" && msg == FAILED
        ),
        "expected EmotePicture Err(FAILED), got {event:?}"
    );
    assert_eq!(
        sent.load(Ordering::SeqCst),
        0,
        "invalid emote mxc must not hit the homeserver"
    );
}

/// Both kinds go one way, each with its own limit and its own form: a file of 1.5 MiB is a
/// picture of a room, cut to a square, and too large for an emoji, which else stays whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_picture_of_a_room_may_be_larger_than_an_emoji_and_is_cut_to_a_square() {
    let mut png = Vec::new();
    images::demo_picture(300, 200)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    // What follows the end of a picture belongs to its file, not to what is seen.
    let mut large = png.clone();
    large.resize(1536 * 1024, 0);
    let loads = async |file: Vec<u8>, ask: fn(&Media, String)| {
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(serve_with(Arc::default(), file).await, tx);
        ask(&media, "mxc://localhost/secret".to_owned());
        let answer = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await;
        answer.expect("no answer").expect("channel open")
    };
    let size = |picture: images::Decoded| (picture.pixels.width(), picture.pixels.height());

    let MatrixEvent::Avatar { result, .. } = loads(large.clone(), Media::fetch_avatar).await else {
        panic!("not the answer for a room's picture");
    };
    let (width, height) = size(result.expect("within the limit"));
    assert_eq!(width, height);

    let MatrixEvent::EmotePicture { result, .. } = loads(large, Media::fetch_emote).await else {
        panic!("not the answer for an emoji");
    };
    let reason = result.map(size).expect_err("beyond the limit");
    assert!(reason.contains("too large"), "{reason}");

    let MatrixEvent::EmotePicture { result, .. } = loads(png, Media::fetch_emote).await else {
        panic!("not the answer for an emoji");
    };
    let (width, height) = size(result.expect("within the limit"));
    assert!(width > height, "an emoji was cut: {width}x{height}");
}

/// Gives an unencrypted room of the test user a picture, then checks that the
/// room list reports it and that the worker fetches it as a small square.
/// Setup as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn room_avatar_is_reported_and_fetched() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat avatar test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let mut png = Vec::new();
    images::demo_picture(300, 200)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    // A room of its own, so the test user is certainly allowed to set the picture.
    let mut request = matrix_sdk::ruma::api::client::room::create_room::v3::Request::new();
    request.name = Some(format!("Avatar test {}", std::process::id()));
    let own_room = uploader.create_room(request).await.unwrap();
    own_room
        .upload_avatar(&mime::IMAGE_PNG, png.clone(), None)
        .await
        .expect("the picture of an own room can be set");
    let room_id = own_room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-avatar-{}", std::process::id()));
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });
    let wait = async {
        let mut asked = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if asked.is_none() => {
                    let avatar = rooms
                        .iter()
                        .find(|room| room.id == room_id)
                        .and_then(|room| room.avatar.clone());
                    if let Some(url) = avatar {
                        assert!(url.starts_with("mxc://"));
                        // Opening a room is what gets the worker's room machinery
                        // going in the app; the fetch itself needs no open room.
                        handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                        handle.send(MatrixCmd::FetchAvatar { url: url.clone() });
                        asked = Some(url);
                    }
                }
                MatrixEvent::Avatar { url, result } => {
                    assert_eq!(Some(&url), asked.as_ref());
                    return result.expect("avatar could not be loaded");
                }
                _ => {}
            }
        }
    };
    let avatar = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the avatar");
    // A square, whatever the shape of the upload, and no larger than kept.
    let (width, height) = (avatar.pixels.width(), avatar.pixels.height());
    assert_eq!(width, height);
    assert!(width > 0 && width <= AVATAR_PIXELS.0, "{width}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = own_room.leave().await;
    let _ = std::fs::remove_dir_all(root);
}

/// As the pictures of the chat do, the small ones come from the file where the server's preview
/// is not there or comes without a byte; and nothing is kept that is empty or damaged.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_picture_is_taken_from_its_file_where_the_preview_comes_empty_or_not_at_all() {
    let (preview, file) = ("thumbnail/pic", "download/pic");
    let png = crate::upload::tests::png(30, 30);
    for ask in [Media::fetch_avatar, Media::fetch_emote] {
        let files = Files::default();
        let (tx, mut rx) = crate::matrix::matrix_event_channel();
        let media = Media::new(files.serve().await, tx);
        let mut comes = async || {
            ask(&media, "mxc://example.org/pic".to_owned());
            let answer = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await;
            match answer.expect("no answer").expect("channel open") {
                MatrixEvent::Avatar { result, .. } | MatrixEvent::EmotePicture { result, .. } => {
                    result.map(|picture| picture.original)
                }
                other => panic!("{}", other.describe()),
            }
        };
        // Neither has anything, and nothing stays of that.
        files.put(preview, b"");
        files.put(file, b"");
        for _ in 0..2 {
            assert_eq!(comes().await, Err(FAILED.to_owned()));
            assert_eq!(files.asked(), [preview, file]);
        }
        // Of the preview only half came: said as such, and asked for again the next time.
        files.put(preview, &png[..20]);
        for _ in 0..2 {
            assert_eq!(comes().await, Err(images::DAMAGED.to_owned()));
            assert_eq!(files.asked(), [preview]);
        }
        files.put(preview, b"");
        files.put(file, &png);
        assert_eq!(comes().await, Ok((30, 30)));
        assert_eq!(files.asked(), [preview, file]);
        files.remove(preview);
        assert_eq!(comes().await, Ok((30, 30)));
        // (The file is kept by now.)
        assert_eq!(
            files.asked(),
            [preview.to_owned(), format!("old/{preview}")]
        );
    }
}
