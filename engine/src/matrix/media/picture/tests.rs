use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::config::SyncSettings;
use matrix_sdk::ruma::MxcUri;
use matrix_sdk::ruma::events::room::MediaSource;
use tokio::sync::Semaphore;

use super::{
    SMALL_FILE, THUMBNAIL_BUDGET, TIMEOUT, ThumbnailPlan, before_the_file, download_for,
    download_for_budgeted, fetch_small_file_directly, load, load_browser, pixel_limit,
    sender_thumb_limits, server_thumb_limits, spawn_blocking_holding_slot, thumbnail_plan,
};
use crate::files::{SaveTo, Saved};
use crate::images::{
    self, BROWSER_FULL_PIXELS, BROWSER_THUMBNAIL_PIXELS, FULL_PIXELS, MAX_DOWNLOAD,
    THUMBNAIL_PIXELS,
};
use crate::matrix::media::Media;
use crate::matrix::media::budget::{
    BROWSER_INFLIGHT_BUDGET_MIB, ByteBudget, TimeoutBudget, cache_copy_allowance,
};
use crate::matrix::media::tests::{Files, serve_with};
use crate::matrix::testing::spawn_that_asks_for_older;
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{ImageSource, MediaRef};
use crate::paths::Paths;
use crate::upload::tests::png;

/// Discriminates `downloads N5` and `R3-8`: every cached thumbnail step reserves at
/// least `limit + cache_copy_allowance` (reverting server thumbnails to 1 MiB fails).
#[test]
fn cached_picture_reservations_include_transfer_and_cache_copy_allowance() {
    let cache_cap = crate::upload::MAX_VIDEO_THUMBNAIL_BYTES as u64;
    assert_eq!(cache_copy_allowance(false, THUMBNAIL_BUDGET), 0);
    assert_eq!(cache_copy_allowance(true, THUMBNAIL_BUDGET), cache_cap);
    assert_eq!(cache_copy_allowance(true, 128_000), 128_000);

    let (server_reserve, server_limit) = server_thumb_limits(true);
    assert_eq!(server_limit, THUMBNAIL_BUDGET);
    assert!(
        server_reserve >= server_limit + cache_copy_allowance(true, server_limit),
        "server thumb reserve {server_reserve} must cover transfer {server_limit} + cache copy"
    );
    assert_eq!(server_thumb_limits(false), (MAX_DOWNLOAD, MAX_DOWNLOAD));

    let (sender_undeclared_res, sender_undeclared_lim) =
        sender_thumb_limits(None, true).expect("undeclared sender thumb allowed");
    assert_eq!(sender_undeclared_lim, THUMBNAIL_BUDGET);
    assert!(
        sender_undeclared_res
            >= sender_undeclared_lim + cache_copy_allowance(true, sender_undeclared_lim)
    );

    let (sender_3m_res, sender_3m_lim) =
        sender_thumb_limits(Some(3 * ByteBudget::MIB), true).expect("3 MiB sender thumb");
    assert!(sender_3m_lim >= 3 * ByteBudget::MIB);
    assert!(sender_3m_res >= sender_3m_lim + cache_copy_allowance(true, sender_3m_lim));
}

/// Discriminates `downloads N6`: a 3 MiB browser sender thumbnail with `thumbnail_info.size`
/// declared downloads directly instead of being capped at 2 MiB and falling back to a
/// much larger full file.
#[tokio::test(flavor = "multi_thread")]
async fn browser_sender_thumbnail_uses_declared_size_up_to_max_download() {
    use matrix_sdk::ruma::mxc_uri;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let thumb_bytes = vec![0x33u8; 3 * 1024 * 1024];
    let full_hit = Arc::new(AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thumb = thumb_bytes.clone();
    let server_full_hit = Arc::clone(&full_hit);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = server_thumb.clone();
            let hit = Arc::clone(&server_full_hit);
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut chunk = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&req);
                let path = text.split(' ').nth(1).unwrap_or("");
                if path.contains("/thumbnail/") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else if path.contains("/sender-thumb") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                } else {
                    hit.store(true, Ordering::Relaxed);
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/huge-full").to_owned()),
        thumbnail: Some((
            MediaSource::Plain(mxc_uri!("mxc://example.org/sender-thumb").to_owned()),
            Some(thumb_bytes.len() as u64),
        )),
    };
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let got = download_for_budgeted(
        &client,
        &media,
        Some(15 * 1024 * 1024),
        false,
        true,
        None,
        Some(&budget),
        &mut deadline,
    )
    .await
    .expect("3 MiB declared sender thumbnail must succeed in browser mode");
    assert!(!got.is_from_full());
    assert_eq!(got.bytes.len(), thumb_bytes.len());
    assert!(
        !full_hit.load(Ordering::Relaxed),
        "must not fall back to 15 MiB full file when 3 MiB sender thumb is declared"
    );
}

/// The frames of a picture that moves come from its whole file, whatever preview there
/// is; and there is an answer to every request, as the app counts what is on its way.
#[tokio::test(flavor = "multi_thread")]
async fn frames_are_made_from_the_whole_file_and_every_request_is_answered() {
    use crate::images::testing::{kitty, kitty_that_plays};
    use crate::images::{Job, Refused};

    let gif = crate::images::demo::demo_animation(crate::model::DEMO_ANIMATION);
    let client = serve_with(Arc::default(), gif).await;
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    let file = |url: &str, preview: Option<&str>| MediaRef {
        full: MediaSource::Plain(url.into()),
        thumbnail: preview.map(|url| (MediaSource::Plain(url.into()), None)),
    };
    let plays = Job {
        id: 7,
        size: (24, 8),
        graphics: kitty_that_plays(),
    };
    let cannot = Job {
        graphics: kitty(),
        ..plays
    };
    let whole = "mxc://example.org/secret";
    let mut asked = Vec::new();
    for (key, media_ref, viewer, job, expected) in [
        // The preview would stand still (and is not there).
        (
            "gif",
            file(whole, Some("mxc://example.org/missing")),
            false,
            plays,
            Ok(24),
        ),
        ("viewer", file(whole, None), true, plays, Ok(24)),
        (
            "missing",
            file("mxc://example.org/missing", None),
            false,
            plays,
            Err(Refused::Failed),
        ),
        (
            "no picture",
            file("mxc://example.org/small", None),
            false,
            plays,
            Err(Refused::Failed),
        ),
        (
            "elsewhere",
            file(whole, None),
            false,
            cannot,
            Err(Refused::Failed),
        ),
    ] {
        media.fetch_animation(key.to_owned(), media_ref, None, viewer, job);
        asked.push((key, viewer, job, expected));
    }
    for _ in 0..asked.len() {
        let answer = tokio::time::timeout(Duration::from_secs(30), answers.recv())
            .await
            .unwrap()
            .unwrap();
        let MatrixEvent::Animation {
            key,
            viewer,
            job,
            result,
        } = answer
        else {
            panic!("{}", answer.describe());
        };
        let at = asked.iter().position(|(asked, ..)| *asked == key).unwrap();
        let (_, for_viewer, for_job, expected) = asked.remove(at);
        assert_eq!((viewer, job), (for_viewer, for_job), "{key}");
        let frames = result.map(|animation| animation.frame_count());
        assert_eq!(frames, expected, "{key}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_decode_slot_stays_held_past_outer_timeout() {
    let slots = Arc::new(Semaphore::new(1));
    let entered = Arc::new(tokio::sync::Notify::new());
    let (tx_release, rx_release) = tokio::sync::oneshot::channel::<()>();

    let permit = slots.clone().acquire_owned().await.unwrap();
    let entered_bg = entered.clone();
    let handle = spawn_blocking_holding_slot(permit, move || {
        entered_bg.notify_one();
        let _ = rx_release.blocking_recv();
        42usize
    });

    entered.notified().await;
    let timed_out = tokio::time::timeout(Duration::from_millis(20), handle).await;
    assert!(timed_out.is_err(), "outer wait should time out");
    assert_eq!(
        slots.available_permits(),
        0,
        "slot must stay held while blocking work is still running"
    );

    let _ = tx_release.send(());
    let reacquired = tokio::time::timeout(Duration::from_secs(5), slots.acquire()).await;
    assert!(
        reacquired.is_ok(),
        "slot must be released once blocking work exits"
    );
}

#[test]
fn browser_thumbnail_policy_uses_smaller_bounds_and_prefers_thumbnails() {
    assert_eq!(pixel_limit(false, false), THUMBNAIL_PIXELS);
    assert_eq!(pixel_limit(false, true), FULL_PIXELS);
    assert_eq!(pixel_limit(true, false), BROWSER_THUMBNAIL_PIXELS);
    assert_eq!(pixel_limit(true, true), BROWSER_FULL_PIXELS);
    assert!(BROWSER_THUMBNAIL_PIXELS.0 < THUMBNAIL_PIXELS.0);
    assert!(BROWSER_FULL_PIXELS.0 < FULL_PIXELS.0);

    // Native skips server thumbnails for declared-small inline files; browser never does.
    assert!(fetch_small_file_directly(false, Some(SMALL_FILE), false));
    assert!(!fetch_small_file_directly(
        false,
        Some(SMALL_FILE + 1),
        false
    ));
    assert!(!fetch_small_file_directly(false, Some(SMALL_FILE), true));
    assert!(!fetch_small_file_directly(true, Some(1024), false));
    assert!(!fetch_small_file_directly(true, Some(SMALL_FILE), false));

    // Thumbnail plan across native/browser, inline/viewer, plain/encrypted, and
    // presence of a sender thumbnail.
    assert_eq!(
        thumbnail_plan(false, false, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(false, false, false, false, None),
        ThumbnailPlan::ServerThumbnail(THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(false, false, false, true, None),
        ThumbnailPlan::FullOnly
    );
    // Native viewer always fetches the whole file (even when a sender thumbnail exists).
    assert_eq!(
        thumbnail_plan(false, true, true, true, None),
        ThumbnailPlan::FullOnly
    );
    assert_eq!(
        thumbnail_plan(false, true, false, false, None),
        ThumbnailPlan::FullOnly
    );
    // Browser inline: encrypted uses sender thumbnail, unencrypted prefers bounded
    // server thumbnail (160x120 by default, or dynamic device-pixel target).
    assert_eq!(
        thumbnail_plan(true, false, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(true, false, true, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, false, false, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_THUMBNAIL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, false, false, false, Some((1080, 648))),
        ThumbnailPlan::ServerThumbnail((1080, 648))
    );
    assert_eq!(
        thumbnail_plan(true, false, false, true, None),
        ThumbnailPlan::FullOnly
    );
    // Browser viewer: encrypted uses sender thumbnail when present, full only when absent;
    // unencrypted uses bounded server thumbnail (480x360 by default, or viewport device pixels).
    assert_eq!(
        thumbnail_plan(true, true, true, true, None),
        ThumbnailPlan::SenderThumbnail
    );
    assert_eq!(
        thumbnail_plan(true, true, false, true, None),
        ThumbnailPlan::FullOnly
    );
    assert_eq!(
        thumbnail_plan(true, true, false, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, true, true, false, None),
        ThumbnailPlan::ServerThumbnail(BROWSER_FULL_PIXELS)
    );
    assert_eq!(
        thumbnail_plan(true, true, true, false, Some((1170, 2048))),
        ThumbnailPlan::ServerThumbnail((1170, 2048))
    );
}

/// What is asked for a picture before its own file, in this order. Whoever answers first is
/// taken, so the order says how much a picture costs, and whom it is asked of.
#[test]
fn a_picture_is_asked_for_in_the_order_that_costs_least() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let mut plain = std::io::Cursor::new(b"x".to_vec());
    let mut encryptor = AttachmentEncryptor::new(&mut plain);
    std::io::copy(&mut encryptor, &mut std::io::sink()).unwrap();
    let keys = encryptor.finish();
    let file = |name: &str, encrypted: bool| {
        let uri = matrix_sdk::ruma::OwnedMxcUri::from(format!("mxc://example.org/{name}"));
        if !encrypted {
            return MediaSource::Plain(uri);
        }
        let (info, hashes) = (keys.encryption_info.clone(), keys.hashes.clone());
        MediaSource::Encrypted(Box::new(EncryptedFile::new(uri, info, hashes)))
    };
    let asked = |encrypted, thumbnail: Option<Option<u64>>, size, full, browser| {
        let media = MediaRef {
            full: file("full", encrypted),
            thumbnail: thumbnail.map(|size| (file("thumb", encrypted), size)),
        };
        before_the_file(&media, Some(size), full, browser, None, browser)
            .iter()
            .map(|step| match (step.from_full, step.thumbnail) {
                (true, _) => "file",
                (false, None) => "sender",
                (false, Some(_)) => "server",
            })
            .collect::<Vec<_>>()
    };
    let (own, none) = (Some(Some(10_000)), None);
    let (small, large) = (SMALL_FILE, SMALL_FILE + 1);
    let (inline, viewer) = (false, true);

    // The terminal: a small file is the picture for the viewer too.
    let terminal = |encrypted, thumb, size, full| asked(encrypted, thumb, size, full, false);
    let all = ["file", "sender", "server"];
    assert_eq!(terminal(false, own, small, inline), all);
    assert_eq!(terminal(false, own, large, inline), all[1..]);
    assert_eq!(terminal(false, none, large, inline), ["server"]);
    assert_eq!(terminal(true, own, large, inline), ["sender"]);
    assert!(terminal(true, none, large, inline).is_empty());
    assert!(terminal(false, own, small, viewer).is_empty());

    // The browser: the server's preview is of a size we ask for, the sender's of any.
    let browser = |encrypted, thumb, full| asked(encrypted, thumb, small, full, true);
    for full in [inline, viewer] {
        assert_eq!(browser(false, own, full), ["server", "sender"]);
        assert_eq!(browser(false, none, full), ["server"]);
        assert_eq!(browser(true, own, full), ["sender"]);
        assert!(browser(true, none, full).is_empty());
    }
    let too_large = Some(Some(MAX_DOWNLOAD + 1));
    assert_eq!(browser(false, too_large, inline), ["server"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_viewer_fetches_encrypted_sender_thumbnail_first_and_falls_back_when_absent() {
    use matrix_sdk::ruma::events::room::EncryptedFile;
    use matrix_sdk_base::crypto::AttachmentEncryptor;

    let encrypt = |plain: &[u8]| {
        let mut input = std::io::Cursor::new(plain);
        let mut enc = AttachmentEncryptor::new(&mut input);
        let mut cipher = Vec::new();
        enc.read_to_end(&mut cipher).unwrap();
        let keys = enc.finish();
        (cipher, keys)
    };
    let (thumb_cipher, thumb_keys) = encrypt(b"THUMB-BYTES");
    let (full_cipher, full_keys) = encrypt(b"FULL-ORIGINAL-BYTES");
    let thumb_len = thumb_cipher.len() as u64;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let thumb_body = Arc::new(thumb_cipher);
    let full_body = Arc::new(full_cipher);
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let thumb_body = thumb_body.clone();
            let full_body = full_body.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let req = String::from_utf8_lossy(&req);
                let path = req.split(' ').nth(1).unwrap_or("");
                let body: &[u8] = if path.ends_with("/thumb") {
                    &thumb_body
                } else if path.ends_with("/full") {
                    &full_body
                } else {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let enc_source = |url: &str, info, hashes| {
        let file = EncryptedFile::new(<&MxcUri>::from(url).to_owned(), info, hashes);
        MediaSource::Encrypted(Box::new(file))
    };
    let with_thumb = MediaRef {
        full: enc_source(
            "mxc://example.org/full",
            full_keys.encryption_info.clone(),
            full_keys.hashes.clone(),
        ),
        thumbnail: Some((
            enc_source(
                "mxc://example.org/thumb",
                thumb_keys.encryption_info.clone(),
                thumb_keys.hashes.clone(),
            ),
            Some(thumb_len),
        )),
    };
    let without_thumb = MediaRef {
        full: enc_source(
            "mxc://example.org/full",
            full_keys.encryption_info.clone(),
            full_keys.hashes.clone(),
        ),
        thumbnail: None,
    };

    // Browser viewer with sender thumbnail: uses sender thumbnail instead of full original.
    assert_eq!(
        download_for(&client, &with_thumb, Some(5_000_000), true, true, None)
            .await
            .unwrap(),
        b"THUMB-BYTES"
    );
    // Native viewer with sender thumbnail: still fetches the full original.
    assert_eq!(
        download_for(&client, &with_thumb, Some(5_000_000), true, false, None)
            .await
            .unwrap(),
        b"FULL-ORIGINAL-BYTES"
    );
    // Browser viewer without a sender thumbnail: falls back to full original.
    assert_eq!(
        download_for(&client, &without_thumb, Some(5_000_000), true, true, None)
            .await
            .unwrap(),
        b"FULL-ORIGINAL-BYTES"
    );
}

/// Uploads a PNG into an unencrypted room of the test user, then checks that the
/// worker presents it as a picture and can fetch and decode both the small version
/// and the whole file. Setup as for the other end-to-end tests:
/// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=... cargo test -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn uploaded_picture_is_fetched_and_decoded() {
    let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
    let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
    let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");

    // The upload is done by a plain SDK client: the app cannot send pictures yet.
    let uploader = Client::builder()
        .homeserver_url(&homeserver)
        .build()
        .await
        .unwrap();
    uploader
        .matrix_auth()
        .login_username(&username, &password)
        .initial_device_display_name("matrix-rat image test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let room = uploader
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    let name = format!("rat-{}.png", std::process::id());
    let mut png = Vec::new();
    images::demo_picture(1200, 700)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let uploaded = png.clone();
    room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-image-{}", std::process::id()));
    let downloads = root.join("downloads");
    let paths = Paths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        log_dir: root.join("log"),
        runtime_dir: root.join("run"),
        profile: "it".into(),
    };
    paths.create_dirs().unwrap();
    let (handle, mut events) = spawn_that_asks_for_older(paths);
    handle.send(MatrixCmd::LoginPassword {
        homeserver,
        username,
        password: password.into(),
    });

    let wait = async {
        let mut opened = false;
        let mut requested = false;
        let mut small = None;
        let mut whole = None;
        let mut saved = None;
        loop {
            match events.recv().await.expect("worker stopped") {
                MatrixEvent::LoginFailed(err)
                | MatrixEvent::Error(err)
                | MatrixEvent::ActionFailed(err) => panic!("{err}"),
                MatrixEvent::Rooms(rooms) if !opened => {
                    if rooms.iter().any(|room| room.id == room_id) {
                        opened = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.clone(),
                            generation: 1,
                        });
                    }
                }
                MatrixEvent::Timeline { messages, .. } if !requested => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.image.as_ref())
                        .find(|image| image.name == name);
                    if let Some(image) = found {
                        requested = true;
                        assert!(image.key.starts_with("mxc://"));
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        // The duplicate is dropped while the first one is running;
                        // from the cache the first may be done before the second is
                        // read, and is then fetched again (checked below).
                        for full in [false, true, true] {
                            handle.send(MatrixCmd::FetchImage {
                                key: image.key.clone(),
                                media: media.clone(),
                                size: image.size,
                                full,
                                max_pixels: None,
                            });
                        }
                        handle.send(MatrixCmd::SaveFile {
                            file: image.attachment().expect("can be saved"),
                            to: SaveTo::Dir(downloads.clone()),
                            open: false,
                            max_bytes: None,
                        });
                    }
                }
                MatrixEvent::Image { full, result, .. } => {
                    let decoded = result.expect("picture could not be loaded");
                    let size = (decoded.pixels.width(), decoded.pixels.height());
                    if full {
                        // A second answer is only a fetch that came after the first
                        // had ended: it must be the same picture.
                        if let Some((original, first)) = &whole {
                            assert_eq!(
                                (original, *first),
                                (&decoded.original, size),
                                "fetched twice, differently"
                            );
                        }
                        whole = Some((decoded.original, size));
                    } else {
                        small = Some((decoded.original, size));
                    }
                }
                MatrixEvent::FileSaved { result, .. } => {
                    saved = Some(result.expect("file could not be saved"));
                }
                _ => {}
            }
            if let (Some(small), Some(whole), Some(saved)) = (small, whole, &saved) {
                return (small, whole, saved.clone());
            }
        }
    };
    let (small, whole, saved) = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("timed out waiting for the picture");
    // The whole file as uploaded; the small version within the thumbnail bounds
    // and of the same shape.
    assert_eq!(whole, ((1200, 700), (1200, 700)));
    let (_, (width, height)) = small;
    assert!(width <= THUMBNAIL_PIXELS.0 && height <= THUMBNAIL_PIXELS.1);
    assert!((width * 700).abs_diff(height * 1200) <= 1200, "{small:?}");
    // The saved file is the upload, byte for byte, under its own name.
    let Saved::Path(saved) = saved else {
        panic!("expected Saved::Path, got {saved:?}");
    };
    assert_eq!(saved, downloads.join(&name));
    assert_eq!(std::fs::read(&saved).unwrap(), uploaded);
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}

/// How the terminal and the browser get a picture for the chat; what they say if they do not.
async fn shown(client: &Client, media: &MediaRef, browser: bool) -> Result<(u32, u32), String> {
    // Too large for the terminal to fetch the file at once.
    let size = Some(SMALL_FILE + 1);
    if browser {
        let loaded = load_browser(client, media, size, false, None, None).await;
        return loaded.map(|picture| picture.original);
    }
    let slot = Arc::new(Semaphore::new(1)).acquire_owned().await.unwrap();
    let loaded = load(client, media, size, false, None, slot).await;
    loaded.map(|picture| picture.original)
}

/// A server that has no preview, and one that answers for it with success and without a byte
/// (while it makes it for someone else): the next way to the picture is taken, each once. When
/// all of them come to nothing, it could not be loaded; nobody says that it is damaged.
#[tokio::test(flavor = "multi_thread")]
async fn a_preview_that_comes_empty_or_not_at_all_leads_to_the_next_way() {
    let media = MediaRef {
        full: MediaSource::Plain("mxc://example.org/pic".into()),
        thumbnail: Some((MediaSource::Plain("mxc://example.org/small".into()), None)),
    };
    let (by_server, by_sender, file) = ("thumbnail/pic", "download/small", "download/pic");
    for (browser, ways) in [
        (true, [by_server, by_sender, file]),
        (false, [by_sender, by_server, file]),
    ] {
        for nothing in [Some(b"".as_slice()), None] {
            for good in 0..=ways.len() {
                let files = Files::default();
                for (n, way) in ways.iter().enumerate() {
                    if n >= good {
                        files.put(way, &png(8, 6));
                    } else if let Some(nothing) = nothing {
                        files.put(way, nothing);
                    }
                }
                let client = files.serve().await;
                let got = shown(&client, &media, browser).await;
                let which = format!("browser {browser}, {nothing:?}, good from {good}");
                if good < ways.len() {
                    assert_eq!(got, Ok((8, 6)), "{which}");
                } else {
                    assert_eq!(got, Err("could not be loaded".to_owned()), "{which}");
                }
                // What the server does not know is asked for at its older address, too.
                let mut asked = Vec::new();
                for (n, way) in ways.iter().enumerate().take(good + 1) {
                    asked.push((*way).to_owned());
                    if n < good && nothing.is_none() {
                        asked.push(format!("old/{way}"));
                    }
                }
                assert_eq!(files.asked(), asked, "{which}");
            }
        }
    }
}

/// A picture that came and is damaged says so, as before. The next time it is asked for on the
/// server again, where it may be whole; that one is kept. What is no picture is kept as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_picture_is_asked_for_again_and_one_that_is_none_is_not() {
    let preview = "thumbnail/pic";
    let media = MediaRef {
        full: MediaSource::Plain("mxc://example.org/pic".into()),
        thumbnail: None,
    };
    let whole = png(8, 6);
    for browser in [true, false] {
        let files = Files::default();
        let client = files.serve().await;
        files.put(preview, &whole[..20]);
        for _ in 0..2 {
            let got = shown(&client, &media, browser).await;
            assert_eq!(got, Err(images::DAMAGED.to_owned()), "browser {browser}");
            assert_eq!(files.asked(), [preview]);
        }
        files.put(preview, &whole);
        for asked in [vec![preview], vec![]] {
            assert_eq!(shown(&client, &media, browser).await, Ok((8, 6)));
            assert_eq!(files.asked(), asked, "browser {browser}");
        }

        let files = Files::default();
        let client = files.serve().await;
        files.put(
            preview,
            b"<html>no picture, and as long as the head of one</html>",
        );
        for asked in [vec![preview], vec![]] {
            let got = shown(&client, &media, browser).await;
            let why = "not a picture this app can read".to_owned();
            assert_eq!(got, Err(why), "browser {browser}");
            assert_eq!(files.asked(), asked, "browser {browser}");
        }
    }
}
