use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::events::room::MediaSource;

use super::{
    BROWSER_INFLIGHT_BUDGET_MIB, BUDGET_WAIT, BUSY_DOWNLOAD, ByteBudget, TimeoutBudget,
    budget_reservation, cache_copy_allowance, whole_file,
};
use crate::audio;
use crate::files::{self, SaveTo};
use crate::images::MAX_DOWNLOAD;
use crate::matrix::MatrixEvent;
use crate::matrix::media::picture::{TIMEOUT, download_for_budgeted, load};
use crate::matrix::media::tests::{serve_with, tiny_png_bytes};
use crate::matrix::media::{IDLE, Media, PARALLEL, Refused, Wanted, download_for_forward};
use crate::model::{Attachment, MediaRef};

#[test]
fn budget_reservation_uses_declared_size_with_slack_and_cap_fallback() {
    let mib = ByteBudget::MIB;
    // 15 KiB voice note reserves declared + 1 MiB slack (2 MiB permits) identically as
    // both reservation and transfer ceiling.
    assert_eq!(
        budget_reservation(Some(15_000), audio::MAX_FILE),
        (15_000 + mib, 15_000 + mib)
    );
    // Exact MiB multiple gets a full 1 MiB of slack (downloads N3).
    assert_eq!(
        budget_reservation(Some(mib), audio::MAX_FILE),
        (2 * mib, 2 * mib)
    );
    // 16 MiB file gets declared / 8 = 2 MiB of slack.
    assert_eq!(
        budget_reservation(Some(16 * mib), audio::MAX_FILE),
        (18 * mib, 18 * mib)
    );
    // Declared larger than cap clamps to cap.
    assert_eq!(
        budget_reservation(Some(200_000_000), MAX_DOWNLOAD),
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    );
    // Unknown size falls back to cap.
    assert_eq!(
        budget_reservation(None, MAX_DOWNLOAD),
        (MAX_DOWNLOAD, MAX_DOWNLOAD)
    );
    assert_eq!(
        budget_reservation(None, audio::MAX_FILE),
        (audio::MAX_FILE, audio::MAX_FILE)
    );
}

/// There is room for a file before it is asked for, and it is kept until the file is there.
/// Waiting for it does not count as time that the download takes.
#[tokio::test(start_paused = true)]
async fn room_is_taken_before_a_download_begins_and_kept_until_it_is_over() {
    let budget = ByteBudget::new(8);
    let others = budget.acquire(8 * ByteBudget::MIB).await.unwrap();
    let begun = AtomicBool::new(false);
    let download = async |limit: u64| {
        begun.store(true, Ordering::SeqCst);
        let at_first = budget.available_permits();
        tokio::time::sleep(Duration::from_secs(9)).await;
        Ok((limit, at_first, budget.available_permits()))
    };
    let (declared, cap) = (Some(3 * ByteBudget::MIB), 6 * ByteBudget::MIB);
    let within = Duration::from_secs(10);
    let file = whole_file(Some(&budget), declared, cap, false, within, download);
    let mut file = std::pin::pin!(file);

    let waits = tokio::time::timeout(Duration::from_secs(60), &mut file).await;
    assert!(waits.is_err() && !begun.load(Ordering::SeqCst));
    drop(others);
    // As much as was declared and 1 MiB more.
    let got = file.await.unwrap();
    assert_eq!(got, (4 * ByteBudget::MIB, 4, 4));
    assert_eq!(budget.available_permits(), 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn small_voice_note_acquires_budget_alongside_four_max_size_pictures() {
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let mut photos = Vec::new();
    for _ in 0..4 {
        photos.push(budget.acquire(MAX_DOWNLOAD).await.unwrap());
    }
    // 80 MiB held by 4 max-size pictures; a 15 KiB voice note reserves only 2 MiB (+1 MiB
    // cache copy = 3 MiB), well below audio::MAX_FILE (96 MiB).
    let (voice_reserve, voice_limit) = budget_reservation(Some(15_000), audio::MAX_FILE);
    let voice_reserve = voice_reserve + cache_copy_allowance(true, voice_limit);
    assert_eq!(budget.permits_for(voice_reserve), 3);
    let voice = tokio::time::timeout(Duration::from_secs(1), budget.acquire(voice_reserve))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(budget.available_permits(), 128 - 80 - 3);
    drop(voice);
    drop(photos);
    assert_eq!(budget.available_permits(), 128);
}

#[tokio::test(flavor = "multi_thread")]
async fn media_fetch_save_audio_video_and_forward_share_single_byte_budget() {
    use matrix_sdk::ruma::mxc_uri;

    let png = tiny_png_bytes();
    let client = serve_with(Arc::default(), png.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

    // Exhaust the shared budget to simulate a 200 MB desktop video in flight.
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    assert_eq!(budget.available_permits(), 0);

    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
    let att = |key: &str| Attachment {
        key: key.to_owned(),
        name: "sample.png".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(png.len() as u64),
        mime: Some("image/png".to_owned()),
        audio: None,
        gif_loop: false,
    };

    // 1. Launch fetch (picture), save (browser download), fetch_audio (in-memory),
    //    fetch_video, and download_for_forward while the budget is exhausted.
    media.fetch(
        "pic-1".to_owned(),
        MediaRef {
            full: src.clone(),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    media.save(
        att("save-1"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(1, att("audio-1"), None);
    media.fetch_video(2, att("video-1"), files::LARGE_FILE);
    let fwd_client = client.clone();
    let fwd_src = src.clone();
    let fwd_budget = media.budget_handle();
    let png_len = png.len() as u64;
    let fwd_task = tokio::spawn(async move {
        download_for_forward(
            &fwd_client,
            &fwd_src,
            Wanted::File(Some(png_len)),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            fwd_budget.as_ref(),
        )
        .await
    });

    // None of the 5 transfers may complete while the budget is held (proving every
    // path acquires the shared budget).
    assert!(
        tokio::time::timeout(Duration::from_millis(80), rx.recv())
            .await
            .is_err(),
        "a media transfer bypassed the shared ByteBudget"
    );
    assert!(
        !fwd_task.is_finished(),
        "forward bypassed the shared ByteBudget"
    );

    // Release the budget: every queued transfer must now succeed cleanly.
    drop(exclusive);

    let mut saw_pic = false;
    let mut saw_save = false;
    let mut saw_audio = false;
    let mut saw_video = false;
    for _ in 0..4 {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::Image { key, result, .. } if key == "pic-1" => {
                assert!(result.is_ok(), "queued picture failed: {:?}", result.err());
                saw_pic = true;
            }
            MatrixEvent::FileSaved { key, result, .. } if key == "save-1" => {
                assert!(result.is_ok(), "queued save failed: {result:?}");
                saw_save = true;
            }
            MatrixEvent::AudioFetched { id: 1, result } => {
                assert!(result.is_ok(), "queued audio failed: {result:?}");
                saw_audio = true;
            }
            MatrixEvent::VideoFetched { id: 2, result } => {
                assert!(result.is_ok(), "queued video failed: {result:?}");
                saw_video = true;
            }
            other => panic!("unexpected event: {}", other.describe()),
        }
    }
    assert!(saw_pic && saw_save && saw_audio && saw_video);
    assert_eq!(fwd_task.await.unwrap().unwrap(), png);
    assert_eq!(budget.available_permits(), 128);
}

/// Discriminates `M-2`: holds 124 of 128 permits (leaving only 4 MiB free) and proves
/// every transfer path (`fetch_audio`, `fetch_video`, `save`, `download_for_forward`,
/// native `fetch`, and browser `download_for_budgeted`) actually reserves its small
/// declared reservation (2-3 MiB <= 4 MiB) rather than its full cap (20-96 MiB, which
/// would block and fail).
#[tokio::test(flavor = "multi_thread")]
async fn all_download_paths_reserve_declared_size_not_full_cap() {
    use matrix_sdk::ruma::mxc_uri;

    let png = tiny_png_bytes();
    let client = serve_with(Arc::default(), png.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());

    // Hold 124 of 128 permits, leaving only 4 MiB available.
    let _held = budget.acquire(124 * ByteBudget::MIB).await.unwrap();
    assert_eq!(budget.available_permits(), 4);

    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());
    let att = |key: &str| Attachment {
        key: key.to_owned(),
        name: "voice.ogg".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(15_000),
        mime: Some("audio/ogg".to_owned()),
        audio: None,
        gif_loop: false,
    };

    // 1. fetch_audio (would need 96 MiB if reserving audio::MAX_FILE).
    media.fetch_audio(1, att("a1"), None);
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fetch_audio blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(
        ev,
        MatrixEvent::AudioFetched {
            id: 1,
            result: Ok(_)
        }
    ));

    // 2. fetch_video (would need 96 MiB if reserving LARGE_FILE).
    media.fetch_video(2, att("v1"), files::LARGE_FILE);
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("fetch_video blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(
        ev,
        MatrixEvent::VideoFetched {
            id: 2,
            result: Ok(_)
        }
    ));

    // 3. save (would need 96 MiB if reserving LARGE_FILE).
    media.save(att("s1"), SaveTo::Download, false, Some(files::LARGE_FILE));
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("save blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(ev, MatrixEvent::FileSaved { result: Ok(_), .. }));

    // 4. download_for_forward (would need 20 MiB if reserving BIG_FILE).
    let fwd = tokio::time::timeout(
        Duration::from_secs(2),
        download_for_forward(
            &client,
            &src,
            Wanted::File(Some(15_000)),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        ),
    )
    .await
    .expect("download_for_forward blocked — reserved cap instead of declared size")
    .unwrap();
    assert_eq!(fwd, png);

    // 5. picture full fetch (would need 20 MiB if reserving MAX_DOWNLOAD).
    media.fetch(
        "pic-full".to_owned(),
        MediaRef {
            full: src.clone(),
            thumbnail: None,
        },
        Some(15_000),
        true,
        None,
    );
    let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("picture full fetch blocked — reserved cap instead of declared size")
        .unwrap();
    assert!(matches!(ev, MatrixEvent::Image { result: Ok(_), .. }));

    // 6. browser picture full fetch with explicit budget (N5: server thumb reserves 3 MiB <= 4 MiB).
    let mut deadline = TimeoutBudget::new(TIMEOUT);
    let media = MediaRef {
        full: src,
        thumbnail: None,
    };
    let got = tokio::time::timeout(
        Duration::from_secs(2),
        download_for_budgeted(
            &client,
            &media,
            Some(15_000),
            true,
            true,
            None,
            Some(&budget),
            &mut deadline,
        ),
    )
    .await
    .expect("browser picture full fetch blocked")
    .unwrap();
    assert_eq!(got.bytes, png);
    assert!(!got.is_from_full());
}

#[tokio::test(flavor = "multi_thread")]
async fn declared_oversize_and_under_declared_transfers_are_enforced_against_budget() {
    use matrix_sdk::ruma::mxc_uri;

    // Serve a 2 MiB body on /secret.
    let two_mib = vec![0x5Au8; 2 * 1024 * 1024];
    let client = serve_with(Arc::default(), two_mib.clone()).await;
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

    // 1. While the budget is completely held, declared-oversize save/audio/video/forward
    //    reject immediately without waiting on the budget.
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    let huge = |key: &str| Attachment {
        key: key.to_owned(),
        name: "huge.bin".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(300_000_000),
        mime: None,
        audio: None,
        gif_loop: false,
    };
    media.save(
        huge("s-big"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(10, huge("a-big"), None);
    media.fetch_video(11, huge("v-big"), files::LARGE_FILE);
    assert!(matches!(
        download_for_forward(
            &client,
            &src,
            Wanted::File(Some(files::BIG_FILE + 1)),
            Some(files::BIG_FILE),
            Duration::from_secs(5),
            IDLE,
            media.budget_handle().as_ref(),
        )
        .await,
        Err(Refused::TooLarge(Some(_)))
    ));
    for _ in 0..3 {
        let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::FileSaved { result: Err(_), .. }
            | MatrixEvent::AudioFetched { result: Err(_), .. }
            | MatrixEvent::VideoFetched {
                result: Err(crate::video::FetchError::TooLarge),
                ..
            } => {}
            other => panic!(
                "expected immediate oversize rejection, got {}",
                other.describe()
            ),
        }
    }
    drop(exclusive);

    // 2. Exact MiB declared size (1 MiB declared, 2 MiB actual) fits within the 1 MiB
    //    slack (`downloads N3`) and succeeds.
    let exact_mib_plus_slack = download_for_forward(
        &client,
        &src,
        Wanted::File(Some(ByteBudget::MIB)),
        Some(files::BIG_FILE),
        Duration::from_secs(5),
        IDLE,
        media.budget_handle().as_ref(),
    )
    .await
    .expect("1 MiB declared + 1 MiB slack must accept a 2 MiB body");
    assert_eq!(exact_mib_plus_slack.len(), two_mib.len());

    // 3. Under-declared transfer (sender claims 15 KiB -> effective limit 15 KiB + 1 MiB,
    //    but server actually sends 2 MiB) fails with an honest "larger than its sender
    //    declared" reason — never lying "up to 100 MB" / "over 100 MB" / "up to 20 MB"
    //    (`downloads N3`).
    let liar = |key: &str| Attachment {
        key: key.to_owned(),
        name: "liar.ogg".to_owned(),
        kind: crate::model::MediaKind::File,
        source: Box::new(src.clone()),
        size: Some(15_000),
        mime: Some("audio/ogg".to_owned()),
        audio: None,
        gif_loop: false,
    };
    media.save(
        liar("s-liar"),
        SaveTo::Download,
        false,
        Some(files::LARGE_FILE),
    );
    media.fetch_audio(20, liar("a-liar"), None);
    media.fetch_video(21, liar("v-liar"), files::LARGE_FILE);
    let fwd_err = download_for_forward(
        &client,
        &src,
        Wanted::File(Some(15_000)),
        Some(files::BIG_FILE),
        Duration::from_secs(5),
        IDLE,
        media.budget_handle().as_ref(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        fwd_err,
        Refused::LargerThanDeclared {
            actual: Some(two_mib.len() as u64),
            declared: 15_000,
        }
    );
    let pic_err = {
        let mut deadline = TimeoutBudget::new(TIMEOUT);
        // `browser = false, full = true` skips server thumbnailing and exercises the
        // full-picture download step with the shared browser ByteBudget attached.
        download_for_budgeted(
            &client,
            &MediaRef {
                full: src.clone(),
                thumbnail: None,
            },
            Some(15_000),
            true,
            false,
            None,
            Some(&budget),
            &mut deadline,
        )
        .await
        .unwrap_err()
    };
    assert!(
        pic_err.contains("larger than its sender declared") && !pic_err.contains("20 MB"),
        "unexpected picture err: {pic_err}"
    );

    for _ in 0..3 {
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            MatrixEvent::FileSaved {
                result: Err(msg), ..
            } => {
                assert!(
                    msg.contains("larger than its sender declared")
                        && !msg.contains("up to 100 MB")
                        && !msg.contains("up to 20 MB"),
                    "unexpected save err: {msg}"
                );
            }
            MatrixEvent::AudioFetched {
                result: Err(msg), ..
            } => {
                assert!(
                    msg.contains("larger than its sender declared")
                        && !msg.contains("over 100 MB")
                        && !msg.contains("up to 100 MB"),
                    "unexpected audio err: {msg}"
                );
            }
            MatrixEvent::VideoFetched {
                result: Err(crate::video::FetchError::LargerThanDeclared),
                ..
            } => {}
            other => panic!(
                "expected under-declared rejection, got {}",
                other.describe()
            ),
        }
    }
}

/// Discriminates `M-1` and `downloads N1` with paused Tokio time:
/// (a) holding `ByteBudget` for 90 s (`> TIMEOUT = 60 s`) still succeeds once released;
/// (b) 4 slow picture fallback steps (each taking 22 s -> 502) hit the single 60 s
///     deadline rather than taking 88+ s.
#[tokio::test(start_paused = true)]
async fn picture_budget_wait_is_outside_deadline_and_multi_step_shares_one_deadline() {
    use matrix_sdk::ruma::mxc_uri;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let png = tiny_png_bytes();
    let slow_hits = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_png = png.clone();
    let server_hits = Arc::clone(&slow_hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let body = server_png.clone();
            let hits = Arc::clone(&server_hits);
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
                if path.contains("/slow") {
                    hits.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_secs(22)).await;
                    let _ = sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
        }
    });
    let client = Client::builder()
        .homeserver_url(format!("http://{addr}"))
        .build()
        .await
        .unwrap();

    // (a) M-1 + R3-7: Hold the entire ByteBudget for 90 s (> TIMEOUT = 60 s, < BUDGET_WAIT)
    //     and run through `Media::fetch` so an outer `rt::timeout(TIMEOUT, ..)` in `fetch`
    //     would fail this test.
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    let (tx, mut rx) = crate::matrix::matrix_event_channel();
    let media = Media::with_budget_for_test(client.clone(), tx, budget.clone());
    let exclusive = budget.acquire(250_000_000).await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(90)).await;
        drop(exclusive);
    });
    let start = tokio::time::Instant::now();
    media.fetch(
        "m1-fast".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let event = rx.recv().await.expect("Media::fetch must emit event");
    match event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "m1-fast");
            assert!(
                result.is_ok(),
                "M-1 violated: budget wait tripped timeout: {:?}",
                result.err()
            );
        }
        other => panic!("unexpected event from Media::fetch: {other:?}"),
    }
    assert!(
        start.elapsed() >= Duration::from_secs(90),
        "expected simulated 90 s budget wait, got {:?}",
        start.elapsed()
    );

    // (b) N1: 4 native fallback steps (small direct -> sender thumb -> server thumb -> full),
    //     each sleeping 22 s before 502, must hit the single 60 s overall deadline during
    //     step 3 (total elapsed ~60 s, <= 3 hits, never reaching step 4 at 88 s).
    let slow_start = tokio::time::Instant::now();
    let slow_media = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/slow-full").to_owned()),
        thumbnail: Some((
            MediaSource::Plain(mxc_uri!("mxc://example.org/slow-thumb").to_owned()),
            Some(4096),
        )),
    };
    let slow_slot = media.slots.clone().acquire_owned().await.unwrap();
    let err = match load(&client, &slow_media, Some(1024), false, None, slow_slot).await {
        Err(err) => err,
        Ok(_) => panic!("expected multi-step slow load to hit overall deadline"),
    };
    let elapsed = slow_start.elapsed();
    assert_eq!(err, "took too long to load");
    assert!(
        elapsed >= TIMEOUT && elapsed < Duration::from_secs(70),
        "expected single ~60 s overall deadline across steps, took {elapsed:?}"
    );
    assert!(
        slow_hits.load(Ordering::Relaxed) <= 3,
        "step 4 should never start after single 60 s deadline expired (hits={})",
        slow_hits.load(Ordering::Relaxed)
    );

    // (c) R3-1: Holding the entire ByteBudget past BUDGET_WAIT (120 s) must fail the
    //     queued picture with BUSY_DOWNLOAD and free its picture slot instead of holding
    //     the slot for up to SAVE_TIMEOUT (30 min).
    let long_exclusive = budget.acquire(250_000_000).await.unwrap();
    let busy_start = tokio::time::Instant::now();
    media.fetch(
        "r3-1-busy".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let busy_event = tokio::time::timeout(BUDGET_WAIT + Duration::from_secs(30), rx.recv())
        .await
        .expect("budget wait was not bounded")
        .expect("Media::fetch must emit busy event after BUDGET_WAIT");
    let busy_elapsed = busy_start.elapsed();
    match busy_event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "r3-1-busy");
            assert_eq!(result.err().as_deref(), Some(BUSY_DOWNLOAD));
        }
        other => panic!("unexpected busy event: {other:?}"),
    }
    assert!(
        busy_elapsed >= BUDGET_WAIT && busy_elapsed < BUDGET_WAIT + Duration::from_secs(10),
        "expected BUDGET_WAIT ({BUDGET_WAIT:?}) bound, got {busy_elapsed:?}"
    );
    assert_eq!(
        media.slots.available_permits(),
        PARALLEL,
        "picture slot must be freed after BUDGET_WAIT expires"
    );
    drop(long_exclusive);

    // Once the budget is free again, the same picture key can be retried and succeeds.
    media.fetch(
        "r3-1-busy".to_owned(),
        MediaRef {
            full: MediaSource::Plain(mxc_uri!("mxc://example.org/fast").to_owned()),
            thumbnail: None,
        },
        Some(png.len() as u64),
        true,
        None,
    );
    let retry_event = rx.recv().await.expect("retry fetch must emit event");
    match retry_event {
        MatrixEvent::Image {
            key,
            full: true,
            result,
        } => {
            assert_eq!(key, "r3-1-busy");
            assert!(result.is_ok(), "retry after budget release must succeed");
        }
        other => panic!("unexpected retry event: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn byte_budget_clamps_oversized_requests_and_serializes_large_transfers() {
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    assert_eq!(budget.permits_for(0), 1);
    assert_eq!(budget.permits_for(1), 1);
    assert_eq!(budget.permits_for(1024 * 1024), 1);
    assert_eq!(budget.permits_for(1024 * 1024 + 1), 2);
    // Desktop 250 MB video clamps to 128 MiB so it never deadlocks.
    assert_eq!(budget.permits_for(250_000_000), 128);

    let exclusive = budget.acquire(250_000_000).await.unwrap();
    // While an exclusive transfer holds the budget, a second transfer waits.
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(1024 * 1024))
            .await
            .is_err()
    );
    drop(exclusive);

    // Once released, a 100 MB save (96 MiB) blocks a concurrent 100 MB video/audio,
    // while one inline photo (20 MiB) still fits alongside it (96 + 20 = 116 <= 128 MiB).
    let save_permit = tokio::time::timeout(Duration::from_secs(1), budget.acquire(100_000_000))
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
            .await
            .is_err()
    );
    let photo_alongside =
        tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
            .await
            .unwrap()
            .unwrap();
    drop(photo_alongside);
    drop(save_permit);

    // Four concurrent max-size inline photos (4 × 20 MiB = 80 MiB <= 128 MiB) run
    // in parallel without blocking each other.
    let mut concurrent = Vec::new();
    for _ in 0..4 {
        concurrent.push(
            tokio::time::timeout(Duration::from_secs(1), budget.acquire(MAX_DOWNLOAD))
                .await
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(concurrent.len(), 4);
    // A 100 MB audio download waits while all 4 max-size photos hold 80 MiB (80 + 96 > 128).
    assert!(
        tokio::time::timeout(Duration::from_millis(30), budget.acquire(audio::MAX_FILE))
            .await
            .is_err()
    );
}
