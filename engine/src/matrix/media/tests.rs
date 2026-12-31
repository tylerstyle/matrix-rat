use matrix_sdk::attachment::AttachmentConfig;
use matrix_sdk::config::SyncSettings;

use super::budget::BROWSER_INFLIGHT_BUDGET_MIB;
use super::*;
use crate::matrix::MatrixCmd;
use crate::matrix::testing::spawn_that_asks_for_older;
use crate::model::{ImageSource, MediaRef};
use crate::paths::Paths;

/// A web server for one test: answers by the last part of the path.
/// `sent` counts the body bytes it managed to write for `/endless`.
pub(super) async fn serve(sent: Arc<std::sync::atomic::AtomicU64>) -> Client {
    serve_with(sent, Vec::new()).await
}

/// Like [`serve`]; `/secret` answers with `secret`, `/tampered` with a damaged copy.
pub(super) async fn serve_with(sent: Arc<std::sync::atomic::AtomicU64>, secret: Vec<u8>) -> Client {
    serve_on(sent, secret, None).await
}

/// Like [`serve_with`], for a client whose requests have `config` (its timeout).
/// `/drip` sends 40 KiB, 8 KiB every 600 ms; `/trickle` 40 bytes, one every 100 ms;
/// `/stall` sends its head and 10 bytes of 4 KiB, then nothing, with the connection
/// kept open.
pub(super) async fn serve_on(
    sent: Arc<std::sync::atomic::AtomicU64>,
    secret: Vec<u8>,
    config: Option<matrix_sdk::config::RequestConfig>,
) -> Client {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let sent = sent.clone();
            let secret = secret.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("");
                let path = path.split('?').next().unwrap_or("").to_owned();
                let with_token = request.to_lowercase().contains("authorization: bearer");
                let head = |status: &str, extra: &str| {
                    format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n")
                };
                if path.ends_with("/small") {
                    let _ = socket
                        .write_all(head("200 OK", "Content-Length: 5\r\n").as_bytes())
                        .await;
                    let _ = socket.write_all(b"hello").await;
                } else if path.ends_with("/secret") || path.ends_with("/tampered") {
                    let mut body = secret;
                    if path.ends_with("/tampered") {
                        body[7] ^= 1;
                    }
                    let extra = format!("Content-Length: {}\r\n", body.len());
                    let _ = socket.write_all(head("200 OK", &extra).as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                } else if path.ends_with("/old") && path.contains("/media/v3/") {
                    // Only at the address of a server without authenticated media.
                    let _ = socket
                        .write_all(head("200 OK", "Content-Length: 3\r\n").as_bytes())
                        .await;
                    let _ = socket.write_all(b"old").await;
                } else if path.ends_with("/drip") {
                    let extra = "Content-Length: 40960\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for _ in 0..5 {
                        if socket.write_all(&[b'd'; 8192]).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(600)).await;
                    }
                } else if path.ends_with("/pause") {
                    // The first piece at once, the second after 0.2 s, the third
                    // after 1.7 s.
                    let extra = "Content-Length: 24576\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for wait in [0, 200, 1500] {
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        if socket.write_all(&[b'p'; 8192]).await.is_err() {
                            return;
                        }
                    }
                } else if path.ends_with("/trickle") {
                    let extra = "Content-Length: 40\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    for _ in 0..40 {
                        if socket.write_all(b"t").await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                } else if path.ends_with("/stall") {
                    let extra = "Content-Length: 4096\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    let _ = socket.write_all(b"0123456789").await;
                    std::future::pending::<()>().await;
                } else if path.ends_with("/declared") {
                    // Says how large it is; the body must never be asked for.
                    let extra = "Content-Length: 999999999\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                } else if path.ends_with("/endless") {
                    // Does not say, and goes on for 256 MB if allowed to.
                    let extra = "Transfer-Encoding: chunked\r\n";
                    let _ = socket.write_all(head("200 OK", extra).as_bytes()).await;
                    let block = vec![b'x'; 64 * 1024];
                    for _ in 0..4096 {
                        let framed = [b"10000\r\n", block.as_slice(), b"\r\n"].concat();
                        if socket.write_all(&framed).await.is_err() {
                            return;
                        }
                        sent.fetch_add(block.len() as u64, Ordering::SeqCst);
                    }
                } else if path.ends_with("/token") {
                    let status = if with_token {
                        "200 OK"
                    } else {
                        "403 Forbidden"
                    };
                    let extra = "Content-Length: 0\r\n";
                    let _ = socket.write_all(head(status, extra).as_bytes()).await;
                } else {
                    let extra = "Content-Length: 0\r\n";
                    let _ = socket
                        .write_all(head("404 Not Found", extra).as_bytes())
                        .await;
                }
            });
        }
    });
    let mut builder = Client::builder().homeserver_url(format!("http://{address}"));
    if let Some(config) = config {
        builder = builder.request_config(config);
    }
    builder.build().await.unwrap()
}

/// A web server for one test, whose files can be changed while it runs, and which notes what it is
/// asked for. It sends them as homeservers do: in chunks, without their length, with a proper end
/// also where there is nothing. A file it does not have is a 404.
#[derive(Clone, Default)]
pub(super) struct Files {
    has: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Files {
    /// `name`: `download/<id>`, or `thumbnail/<id>` for a preview, of whatever size.
    pub(super) fn put(&self, name: &str, bytes: &[u8]) {
        let mut has = self.has.lock().unwrap();
        has.insert(name.to_owned(), bytes.to_vec());
    }

    pub(super) fn remove(&self, name: &str) {
        self.has.lock().unwrap().remove(name);
    }

    /// What was asked for since the last time, by name, with an `old/` in front at the address
    /// that wants no token.
    pub(super) fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    pub(super) async fn serve(&self) -> Client {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let files = self.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let files = files.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8_lossy(&request).into_owned();
                    let path = request.split([' ', '?']).nth(1).unwrap_or("");
                    let kind = if path.contains("/thumbnail/") {
                        "thumbnail"
                    } else {
                        "download"
                    };
                    let name = format!("{kind}/{}", path.rsplit('/').next().unwrap_or(""));
                    let old = if path.contains("/media/v3/") {
                        "old/"
                    } else {
                        ""
                    };
                    files.asked.lock().unwrap().push(format!("{old}{name}"));
                    let body = files.has.lock().unwrap().get(&name).cloned();
                    let status = if body.is_some() {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n"
                    );
                    let mut answer = head.into_bytes();
                    if let Some(body) = body.filter(|body| !body.is_empty()) {
                        answer.extend(format!("{:x}\r\n", body.len()).into_bytes());
                        answer.extend(body);
                        answer.extend(b"\r\n");
                    }
                    answer.extend(b"0\r\n\r\n");
                    let _ = socket.write_all(&answer).await;
                });
            }
        });
        let builder = Client::builder().homeserver_url(format!("http://{address}"));
        builder.build().await.unwrap()
    }
}

/// Discriminates `downloads N2`: native `download_for_forward` (`max_bytes = None`)
/// accepts a transfer whose declared size exceeds 100 MB and whose real body exceeds
/// `BIG_FILE` (20 MB), counting real bytes without applying the browser cap.
#[tokio::test(flavor = "multi_thread")]
async fn native_download_for_forward_is_unbounded_and_counts_real_bytes() {
    use matrix_sdk::ruma::mxc_uri;

    let over_big = vec![0x7Eu8; (files::BIG_FILE as usize) + 1024];
    let client = serve_with(Arc::default(), over_big.clone()).await;
    let src = MediaSource::Plain(mxc_uri!("mxc://example.org/secret").to_owned());

    // Native (max_bytes = None): declared 150 MB (> LARGE_FILE) and actual > BIG_FILE succeeds.
    let got = download_for_forward(
        &client,
        &src,
        Wanted::File(Some(150_000_000)),
        None,
        Duration::from_secs(10),
        IDLE,
        None,
    )
    .await
    .expect("native cross-boundary forward must remain unbounded");
    assert_eq!(got.len(), over_big.len());

    // Browser (max_bytes = Some(BIG_FILE)): rejects actual > BIG_FILE even when undeclared.
    let budget = ByteBudget::new(BROWSER_INFLIGHT_BUDGET_MIB);
    assert_eq!(
        download_for_forward(
            &client,
            &src,
            Wanted::File(None),
            Some(files::BIG_FILE),
            Duration::from_secs(10),
            IDLE,
            Some(&budget),
        )
        .await,
        Err(Refused::TooLarge(Some(over_big.len() as u64)))
    );
}

pub(super) fn tiny_png_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([10, 20, 30, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// A panic while a lock of `Media` was held (a decoder's, say) used to make every
/// later fetch panic on the poisoned lock: no picture, avatar or sound loaded again.
#[tokio::test(flavor = "multi_thread")]
async fn fetches_go_on_after_a_panic_poisoned_the_locks() {
    use matrix_sdk::ruma::mxc_uri;

    let client = serve(Arc::default()).await;
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    crate::locks::poison(&media.busy);
    crate::locks::poison(&media.fetches);
    crate::locks::poison(&media.audio);
    crate::locks::poison(&media.video);
    crate::locks::poison(&media.speech);
    let missing = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/missing").to_owned()),
        thumbnail: None,
    };
    // Twice: the first fetch must also take its key out of `busy` again, or the
    // second would never be asked.
    for _ in 0..2 {
        media.fetch("pic".to_owned(), missing.clone(), None, true, None);
        let answer = tokio::time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match answer {
            MatrixEvent::Image {
                full: true,
                result: Err(_),
                ..
            } => {}
            other => panic!("{}", other.describe()),
        }
    }
    media.cancel_audio();
    media.cancel_video();
    media.cancel_speech(1);
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_deduplicates_in_flight_picture_requests() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use matrix_sdk::ruma::mxc_uri;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut png = Vec::new();
    images::demo_picture(4, 4)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let png = Arc::new(png);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);

    let server_requests = requests.clone();
    let server_png = png.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let requests = server_requests.clone();
            let started_tx = started_tx.clone();
            let mut release = release_rx.clone();
            let png = server_png.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                let _ = release.wait_for(|&open| open).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    png.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&png).await;
            });
        }
    });

    let client = Client::builder()
        .homeserver_url(format!("http://{address}"))
        .build()
        .await
        .unwrap();
    let (events, mut answers) = crate::matrix::matrix_event_channel();
    let media = Media::new(client, events);
    let pic = MediaRef {
        full: MediaSource::Plain(mxc_uri!("mxc://example.org/pic").to_owned()),
        thumbnail: None,
    };

    // First fetch for (key, full=true) reaches the server and pauses on the gate.
    media.fetch("pic".to_owned(), pic.clone(), None, true, None);
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // A second fetch of the same (key, full=true) while in flight is dropped by `busy`.
    media.fetch("pic".to_owned(), pic.clone(), None, true, None);

    // The same key with `full=false` is tracked separately and starts its own request,
    // while a repeat of (key, full=false) while in flight is also dropped.
    media.fetch("pic".to_owned(), pic.clone(), None, false, None);
    tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    media.fetch("pic".to_owned(), pic.clone(), None, false, None);

    // Release both in-flight responses: one answer per (key, full), two HTTP requests total.
    let _ = release_tx.send(true);
    let mut got = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            MatrixEvent::Image {
                key,
                full,
                result: Ok(_),
            } => got.push((key, full)),
            other => panic!("{}", other.describe()),
        }
    }
    got.sort();
    assert_eq!(
        got,
        vec![("pic".to_owned(), false), ("pic".to_owned(), true)]
    );
    let extra = tokio::time::timeout(Duration::from_millis(200), answers.recv()).await;
    assert!(
        extra.is_err(),
        "duplicate in-flight fetch sent a second answer"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);

    // Once finished, `busy` clears so a later fetch of the same picture answers again.
    media.fetch("pic".to_owned(), pic, None, true, None);
    let event = tokio::time::timeout(Duration::from_secs(5), answers.recv())
        .await
        .unwrap()
        .unwrap();
    match event {
        MatrixEvent::Image {
            key,
            full: true,
            result: Ok(_),
        } => assert_eq!(key, "pic"),
        other => panic!("{}", other.describe()),
    }
}

/// Uploads a PNG into an unencrypted room, has the worker show it and fetch its small
/// version (which the SDK caches), and then asks the doctor's question: the stores
/// have sizes and the cached media counts the picture, with a size above zero. Setup
/// as for the other end-to-end tests.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local homeserver"]
async fn doctor_store_sizes_and_media_metrics_report_a_cached_picture() {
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
        .initial_device_display_name("matrix-rat doctor test")
        .send()
        .await
        .unwrap();
    uploader.sync_once(SyncSettings::default()).await.unwrap();
    let room = uploader
        .joined_rooms()
        .into_iter()
        .find(|room| !room.encryption_state().is_encrypted())
        .expect("the test user has joined an unencrypted room");
    let name = format!("rat-doctor-{}.png", std::process::id());
    let mut png = Vec::new();
    images::demo_picture(640, 480)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    room.send_attachment(&name, &mime::IMAGE_PNG, png, AttachmentConfig::new())
        .await
        .unwrap();
    let room_id = room.room_id().to_string();

    let root = std::env::temp_dir().join(format!("matrix-rat-doctor-{}", std::process::id()));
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
        let mut fetched = false;
        let mut generation = 0u64;
        let mut sizes = None;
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
                MatrixEvent::Timeline { messages, .. } if !fetched => {
                    let found = messages
                        .iter()
                        .filter_map(|m| m.image.as_ref())
                        .find(|image| image.name == name);
                    if let Some(image) = found {
                        fetched = true;
                        let ImageSource::Matrix(media) = &image.source else {
                            panic!("not a Matrix source");
                        };
                        handle.send(MatrixCmd::FetchImage {
                            key: image.key.clone(),
                            media: media.clone(),
                            size: image.size,
                            full: false,
                            max_pixels: None,
                        });
                    }
                }
                MatrixEvent::Image { result, .. } if generation == 0 => {
                    result.expect("picture could not be loaded");
                    generation = 7;
                    handle.send(MatrixCmd::MeasureStores { generation });
                }
                MatrixEvent::DoctorStoreSizes {
                    generation: g,
                    sizes: found,
                } => {
                    assert_eq!(g, generation, "an answer for another request");
                    sizes = Some(found.expect("the sizes could not be read"));
                }
                MatrixEvent::DoctorMediaMetrics {
                    generation: g,
                    metrics,
                } => {
                    assert_eq!(g, generation, "an answer for another request");
                    let metrics = metrics.expect("the media could not be measured");
                    // The cache may not hold the event yet: ask again a few times.
                    if metrics.images.count == 0 && generation < 12 {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        generation += 1;
                        handle.send(MatrixCmd::MeasureStores { generation });
                        continue;
                    }
                    return (sizes.expect("sizes came before the media"), metrics);
                }
                _ => {}
            }
        }
    };
    let (sizes, metrics) = tokio::time::timeout(Duration::from_secs(90), wait)
        .await
        .expect("timed out waiting for the doctor's measurements");
    // SQLite tells all four of its sizes, each above zero once the app has synced.
    for (label, size) in [
        ("state", sizes.state),
        ("crypto", sizes.crypto),
        ("event cache", sizes.event_cache),
        ("media", sizes.media),
    ] {
        assert!(size.is_some_and(|bytes| bytes > 0), "{label}: {size:?}");
    }
    assert!(metrics.total_count >= 1, "{metrics:?}");
    assert!(metrics.total_size > 0, "{metrics:?}");
    assert!(metrics.images.count >= 1, "{metrics:?}");
    assert!(metrics.images.size > 0, "{metrics:?}");
    handle.send(MatrixCmd::Shutdown);
    while events.recv().await.is_some() {}
    let _ = std::fs::remove_dir_all(root);
}
